use gents_documents::{CommandRun, CommandRunState, TaskCommand};

use super::*;
use crate::test_support::doubles::SpyCommandHost;
use crate::triggers::engine::command::{
    admit_command, boot_recovery_decision, manual_claim_decision,
};
use crate::triggers::engine::manual_command_source::{
    recover_orphaned_command_task_runs, ManualCommandSource,
};

fn command_task(argv: &[&str], timeout_secs: Option<i64>) -> ResolvedTask {
    ResolvedTask {
        emit_outcome: false,
        task_id: "tick".into(),
        name: None,
        agent_did: String::new(),
        prompt_template: String::new(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        output_schema_ref: None,
        hooks: Vec::new(),
        command: Some(TaskCommand {
            argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
            timeout_secs,
        }),
    }
}

struct CommandFixture {
    engine: TriggerEngine,
    host: Arc<SpyCommandHost>,
    materializer: Arc<SpyMaterializer>,
    _snapshot: watch::Sender<Arc<ActiveRuntimeSnapshot>>,
}

impl Drop for CommandFixture {
    fn drop(&mut self) {
        self.engine.command_shutdown.cancel();
    }
}

fn command_fixture(
    task: ResolvedTask,
    concurrency: ConcurrencyMode,
    budget: u32,
) -> CommandFixture {
    let mut schedule = resolved_schedule_with_concurrency("tick-trigger", task, concurrency);
    schedule.max_fires_per_hour = budget;
    let (tx, rx) = watch::channel(snapshot_with_schedules(RapidHashMap::from_iter([(
        "tick-trigger".to_owned(),
        schedule,
    )])));
    let host = SpyCommandHost::new();
    let materializer = SpyMaterializer::new();
    let engine = TriggerEngine::new(rx, materializer.clone()).with_command_host(host.clone());
    CommandFixture {
        engine,
        host,
        materializer,
        _snapshot: tx,
    }
}

fn schedule_fire(fixture: &CommandFixture, fire_key: &str) -> FireIntent {
    let snapshot = fixture.engine.snapshot_rx.borrow().clone();
    let schedule = snapshot.active_schedules().get("tick-trigger").unwrap();
    FireIntent {
        trigger_id: Some("tick-trigger".into()),
        trigger_kind: TriggerKind::Schedule,
        task: schedule.task.clone(),
        concurrency: schedule.concurrency,
        event_vars: serde_json::json!({"trigger_kind": "schedule"}),
        doc_vars: None,
        correlation: None,
        group_vars: None,
        trigger_context: None,
        args_vars: None,
        durable_fire_key: fire_key.into(),
        pre_materialized_request_id: None,
        event_source_generation: None,
        manual_command_run: None,
        on_result: Box::new(|_| {}),
    }
}

fn started(result: FireResult) -> String {
    match result {
        FireResult::CommandStarted { run_id } => run_id,
        other => panic!("expected the command to start, got {other:?}"),
    }
}

fn record_of(runs: &[CommandRun], run_id: &str) -> CommandRun {
    runs.iter()
        .rev()
        .find(|run| run.run_id == run_id)
        .cloned()
        .unwrap_or_else(|| panic!("no record of run {run_id}: {runs:#?}"))
}

#[nuclei::test]
async fn command_admission_matches_lean() {
    gents_lean_vocab::families::triggers_command_run_admit::replay(|input| {
        admit_command(input.concurrency, input.running)
    });
}

#[nuclei::test]
async fn manual_claim_decision_matches_lean() {
    gents_lean_vocab::families::triggers_command_run_manual_claim_decision::replay(|input| {
        manual_claim_decision(input.state, input.matches_local_node, input.task)
    });
}

#[nuclei::test]
async fn boot_recovery_decision_matches_lean() {
    gents_lean_vocab::families::triggers_command_run_boot_recovery_decision::replay(|input| {
        boot_recovery_decision(input.state, input.matches_local_node)
    });
}

#[nuclei::test]
async fn a_command_fire_runs_its_command_and_records_exit_and_output_without_a_request() {
    let fixture = command_fixture(
        command_task(&["sh", "-c", "pwd; echo to-stderr >&2; exit 3"], None),
        ConcurrencyMode::Parallel,
        gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
    );
    let run_id = started(
        fixture
            .engine
            .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
            .await,
    );
    let runs = fixture
        .host
        .runs_when(|runs| SpyCommandHost::finished(runs, &run_id))
        .await;
    assert_eq!(runs[0].state, CommandRunState::Running, "{runs:#?}");
    let finished = record_of(&runs, &run_id);
    assert_eq!(finished.state, CommandRunState::Failed);
    assert_eq!(finished.exit_code, Some(3));
    let tail = finished.output_tail.unwrap();
    let root = fixture.host.root.path().canonicalize().unwrap();
    assert!(
        tail.contains(root.to_str().unwrap()) && tail.contains("to-stderr"),
        "the run ran in the command root and kept both streams: {tail}"
    );
    match fixture
        .engine
        .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
        .await
    {
        FireResult::Duplicate { request_id } => assert_eq!(request_id, run_id),
        other => panic!("a source re-emitting a finished fire is a duplicate, got {other:?}"),
    }
    assert!(
        fixture.materializer.calls().is_empty(),
        "a command fire writes no AgentRequest"
    );
}

#[nuclei::test]
async fn a_command_past_its_timeout_is_recorded_as_timed_out() {
    let fixture = command_fixture(
        command_task(&["sleep", "30"], Some(1)),
        ConcurrencyMode::Parallel,
        gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
    );
    let run_id = started(
        fixture
            .engine
            .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
            .await,
    );
    let runs = fixture
        .host
        .runs_when(|runs| SpyCommandHost::finished(runs, &run_id))
        .await;
    assert_eq!(record_of(&runs, &run_id).state, CommandRunState::TimedOut);
}

#[nuclei::test]
async fn a_serial_trigger_skips_a_fire_while_its_command_runs() {
    let fixture = command_fixture(
        command_task(&["sleep", "30"], None),
        ConcurrencyMode::Serial,
        gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
    );
    let first = started(
        fixture
            .engine
            .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
            .await,
    );
    match fixture
        .engine
        .dispatch(schedule_fire(&fixture, "schedule:tick:2"))
        .await
    {
        FireResult::Skipped { reason } => assert_eq!(reason, SERIAL_BUSY),
        other => panic!("a serial fire must skip while a run is going, got {other:?}"),
    }
    match fixture
        .engine
        .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
        .await
    {
        FireResult::Duplicate { request_id } => assert_eq!(request_id, first),
        other => panic!("the running fire's own key is a duplicate, got {other:?}"),
    }
    fixture.engine.command_shutdown.cancel();
    let runs = fixture
        .host
        .runs_when(|runs| SpyCommandHost::finished(runs, &first))
        .await;
    assert_eq!(record_of(&runs, &first).state, CommandRunState::Interrupted);
    assert_eq!(
        runs.iter()
            .filter(|run| run.state == CommandRunState::Running)
            .count(),
        1,
        "only one command ever started: {runs:#?}"
    );
}

#[nuclei::test]
async fn a_latest_only_fire_interrupts_the_running_command_before_its_own_starts() {
    let fixture = command_fixture(
        command_task(&["sleep", "30"], None),
        ConcurrencyMode::LatestOnly,
        gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
    );
    let first = started(
        fixture
            .engine
            .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
            .await,
    );
    fixture
        .host
        .runs_when(|runs| runs.iter().any(|(_, run)| run.run_id == first))
        .await;
    let second = started(
        fixture
            .engine
            .dispatch(schedule_fire(&fixture, "schedule:tick:2"))
            .await,
    );
    let runs = fixture
        .host
        .runs_when(|runs| {
            SpyCommandHost::finished(runs, &first)
                && runs.iter().any(|(_, run)| run.run_id == second)
        })
        .await;
    let order = runs
        .iter()
        .map(|run| (run.run_id == first, run.state))
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        vec![
            (true, CommandRunState::Running),
            (true, CommandRunState::Interrupted),
            (false, CommandRunState::Running),
        ],
        "the superseded run ends before the latest one starts, so last_run ends on the latest"
    );
}

#[nuclei::test]
async fn a_parallel_trigger_runs_overlapping_commands() {
    let fixture = command_fixture(
        command_task(&["sleep", "30"], None),
        ConcurrencyMode::Parallel,
        gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
    );
    let first = started(
        fixture
            .engine
            .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
            .await,
    );
    let second = started(
        fixture
            .engine
            .dispatch(schedule_fire(&fixture, "schedule:tick:2"))
            .await,
    );
    let runs = fixture
        .host
        .runs_when(|runs| {
            [&first, &second]
                .iter()
                .all(|id| runs.iter().any(|(_, run)| &run.run_id == *id))
        })
        .await;
    assert!(
        runs.iter().all(|run| run.state == CommandRunState::Running),
        "both runs are going at once: {runs:#?}"
    );
}

#[nuclei::test]
async fn a_queued_serial_command_fire_is_refused() {
    let fixture = command_fixture(
        command_task(&["true"], None),
        ConcurrencyMode::QueuedSerial,
        gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
    );
    match fixture
        .engine
        .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
        .await
    {
        FireResult::Rejected { error } => assert!(error.contains("queued_serial"), "{error}"),
        other => panic!("queued_serial has no queue for a command, got {other:?}"),
    }
    assert!(fixture.host.runs.lock().unwrap().is_empty());
}

#[nuclei::test]
async fn a_command_trigger_past_its_fire_budget_stops_without_running() {
    let fixture = command_fixture(command_task(&["true"], None), ConcurrencyMode::Parallel, 1);
    let first = started(
        fixture
            .engine
            .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
            .await,
    );
    match fixture
        .engine
        .dispatch(schedule_fire(&fixture, "schedule:tick:2"))
        .await
    {
        FireResult::BudgetExhausted { reason } => {
            assert!(reason.contains("budget of 1 fires"), "{reason}")
        }
        other => panic!("the second fire in the hour exceeds a budget of one, got {other:?}"),
    }
    let stops = fixture.host.stops.lock().unwrap().clone();
    assert_eq!(stops.len(), 1, "the Trigger is stopped once: {stops:?}");
    assert_eq!(stops[0].0, "tick-trigger");
    let runs = fixture
        .host
        .runs_when(|runs| SpyCommandHost::finished(runs, &first))
        .await;
    assert!(
        runs.iter().all(|run| run.run_id == first),
        "only the admitted fire ran: {runs:#?}"
    );
}

#[nuclei::test]
async fn a_latest_only_fire_past_its_budget_leaves_the_running_command_going() {
    let fixture = command_fixture(
        command_task(&["sleep", "1"], None),
        ConcurrencyMode::LatestOnly,
        1,
    );
    let first = started(
        fixture
            .engine
            .dispatch(schedule_fire(&fixture, "schedule:tick:1"))
            .await,
    );
    match fixture
        .engine
        .dispatch(schedule_fire(&fixture, "schedule:tick:2"))
        .await
    {
        FireResult::BudgetExhausted { .. } => {}
        other => panic!("the second fire in the hour exceeds a budget of one, got {other:?}"),
    }
    let runs = fixture
        .host
        .runs_when(|runs| SpyCommandHost::finished(runs, &first))
        .await;
    assert_eq!(
        record_of(&runs, &first).state,
        CommandRunState::Succeeded,
        "a fire the budget refused supersedes nothing: {runs:#?}"
    );
}

#[nuclei::test]
async fn an_event_fire_of_a_command_task_is_refused() {
    let fixture = command_fixture(
        command_task(&["true"], None),
        ConcurrencyMode::Parallel,
        gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
    );
    let mut intent = schedule_fire(&fixture, "event:tick:1");
    intent.trigger_kind = TriggerKind::Event;
    match fixture.engine.dispatch(intent).await {
        FireResult::Rejected { error } => {
            assert!(error.contains("not an event Trigger"), "{error}")
        }
        other => panic!("event sources read as an Agent, got {other:?}"),
    }
}

/// A schedule fires a command Task through the production engine: the Node
/// runs the command in its tool root, records the run on the Trigger, and no
/// AgentRequest is written.
#[nuclei::test]
async fn a_schedule_fires_a_command_task_with_no_agent_request_e2e() {
    let (db, _user, client, behavior) = signed_materializer_agent("command-task-e2e").await;
    let node = db.node.clone();
    let owner = behavior.node_did().to_owned();
    let config = serde_json::from_value(serde_json::json!({
        "node":{"node_did":owner},
        "default_agent_selection":{"node_did":owner,"default_agent_did":behavior.agent_did},
        "tasks":[{"node_did":owner,"task_id":"tick","command":{"argv":["sh","-c","echo ran > marker; echo tick-output"]}}],
        "schedules":[{"node_did":owner,"schedule_id":"every-minute","cadence":{"kind":"interval","interval_secs":60}}],
        "triggers":[{"node_did":owner,"trigger_id":"tick-trigger","task_id":"tick","source":{"kind":"schedule","schedule_id":"every-minute"},"concurrency":"serial"}]
    }))
    .unwrap();
    let trigger_doc_id = apply_user_config(&client, &config, "tick-trigger").await;
    let schedule_doc = node
        .execute(r#"{ Schedule(filter: { schedule_id: { _eq: "every-minute" } }) { _docID } }"#)
        .await;
    let schedule_doc_id =
        gents_store::graphql::rows::<serde_json::Value>(&schedule_doc, "Schedule").unwrap()[0]
            ["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
    gents_documents::update_trigger_runtime_fields(
        &node,
        &owner,
        "tick-trigger",
        gents_documents::TriggerRuntimeUpdate {
            next_run_at: Some((Utc::now() - ChronoDuration::seconds(1)).to_rfc3339()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let task = command_task(&["sh", "-c", "echo ran > marker; echo tick-output"], None);
    let schedule = ResolvedSchedule {
        session_id_template: None,
        create_session: false,
        max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
        trigger_doc_id,
        schedule_doc_id,
        schedule_id: "every-minute".into(),
        task,
        cadence: ScheduleCadence::Interval { interval_secs: 60 },
        concurrency: ConcurrencyMode::Serial,
    };
    let snapshot = snapshot_with_agent_and_schedules(
        behavior.clone(),
        RapidHashMap::from_iter([("tick-trigger".to_owned(), schedule)]),
    );
    let (_tx, rx) = watch::channel(snapshot);
    let root = tempfile::tempdir().unwrap();
    gents_session::surface_root::root_publication::set_workspace_root_with_readers(
        &client,
        &owner,
        &root.path().canonicalize().unwrap().to_string_lossy(),
        None,
        true,
        &[],
    )
    .await
    .expect("the operator publishes the tool root");
    let cancel = CancellationToken::new();
    let source: Box<dyn TriggerSource> = Box::new(
        ScheduleSource::new(rx.clone(), node.clone(), cancel.clone())
            .with_tick_every(Duration::from_millis(50)),
    );
    let engine = TriggerEngine::new(
        rx.clone(),
        Arc::new(ProductionMaterializer::new(node.clone(), rx)),
    )
    .with_command_host(Arc::new(
        crate::triggers::engine::command::ProductionCommandHost::new(
            node.clone(),
            Some(root.path().to_path_buf()),
            true,
        ),
    ));
    let engine_cancel = cancel.clone();
    let engine_handle = nuclei::spawn(async move { engine.run(vec![source], engine_cancel).await });

    let query = r#"{ Trigger(filter: { trigger_id: { _eq: "tick-trigger" } }) { last_status fire_count last_run } }"#;
    let trigger = gents_store::test_support::read_when_changed(
        &node,
        "Trigger",
        "the scheduled command finishes and its fire is counted",
        async || {
            let response = node.execute(query).await;
            let rows =
                gents_store::graphql::rows::<serde_json::Value>(&response, "Trigger").unwrap();
            let row = rows[0].clone();
            if row["last_run"]["finished_at"].is_string() && row["fire_count"] == 1 {
                Ok(row)
            } else {
                Err(row)
            }
        },
    )
    .await;
    cancel.cancel();
    let _ = engine_handle.await;

    let run: CommandRun = serde_json::from_value(trigger["last_run"].clone()).unwrap();
    assert_eq!(run.state, CommandRunState::Succeeded, "{trigger}");
    assert_eq!(run.exit_code, Some(0));
    assert_eq!(run.output_tail.as_deref(), Some("tick-output"));
    assert_eq!(trigger["last_status"], "fired");
    assert_eq!(trigger["fire_count"], 1);
    assert_eq!(
        std::fs::read_to_string(root.path().join("marker")).unwrap(),
        "ran\n",
        "the command ran in the node's tool root"
    );
    let explanation = client
        .transact_readonly("trigger.explain", |txn| {
            let owner = owner.as_str();
            Box::pin(gents_documents::trigger_explain::explain_trigger_in_txn(
                txn,
                owner,
                "tick-trigger",
                None,
            ))
        })
        .await
        .expect("trigger explain reads a command Task's Trigger");
    let steps = explanation.metadata["steps"].as_array().unwrap();
    let task_step = steps.iter().find(|step| step["name"] == "task").unwrap();
    assert_eq!(task_step["status"], "passed", "{steps:#?}");
    for access in [&client, &agent_access(&node, &behavior)] {
        let requests = access.execute("{ AgentRequest { _docID } }").await.unwrap();
        assert_eq!(
            requests["data"]["AgentRequest"],
            serde_json::json!([]),
            "a command Task's fire writes no AgentRequest"
        );
    }
}

async fn apply_user_pack_config(
    client: &gents_store::config_client::ConfigAccess,
    config: &gents_documents::NodeExportConfig,
) {
    let plan = gents_documents::DesiredStateApplyPlan::from_node_export_config(config).unwrap();
    client
        .transact_write("test.command_task_config", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

/// Who may create, read, update and delete a `CommandTaskRun` document,
/// replayed against DefraDB in the order Lean (`command_task_runs`) decides it.
#[nuclei::test]
async fn command_task_run_access_matches_lean() {
    use gents_store::identity::NodeIdentity as _;

    let (db, user, client, behavior) = signed_materializer_agent("command-task-run-access").await;
    let node = db.node.clone();
    let owner = behavior.node_did().to_owned();
    let agent = agent_access(&node, &behavior);
    let runtime = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(&owner).unwrap(),
    );
    let config = serde_json::from_value(serde_json::json!({
        "node":{"node_did":owner},
        "default_agent_selection":{"node_did":owner,"default_agent_did":behavior.agent_did},
        "tasks":[{"node_did":owner,"task_id":"manual-cmd","command":{"argv":["true"]}}]
    }))
    .unwrap();
    apply_user_pack_config(&client, &config).await;

    let (node_doc_id, task_doc_id) = client
        .transact_readonly("test.command_run_access_ids", |txn| {
            let owner = owner.clone();
            Box::pin(async move {
                let (node_doc_id, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Node,
                    &owner,
                    &owner,
                )
                .await?
                .expect("Node document");
                let (task_doc_id, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Task,
                    &owner,
                    "manual-cmd",
                )
                .await?
                .expect("Task document");
                Ok::<_, anyhow::Error>((node_doc_id, task_doc_id))
            })
        })
        .await
        .unwrap();

    let readonly = gents_store::test_support::test_identity("command-task-run-readonly");
    let readonly_did = identity::Did::new(readonly.did()).unwrap();
    gents_store::test_support::grant_operator_user(&node, db.node_identity.as_ref(), &readonly)
        .await;
    client
        .transact_write("test.grant_readonly_runtime_reader", |txn| {
            let node_doc_id = node_doc_id.clone();
            let readonly_did = readonly_did.clone();
            Box::pin(async move {
                txn.add_actor_relationship(
                    gents_protocol::schemas::NODE_NAME,
                    &node_doc_id,
                    "runtime_reader",
                    &readonly_did,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    let readonly_access = db.client_access(&readonly);
    let node_read = readonly_access
        .execute(&format!(
            r#"{{ Node(filter: {{ node_did: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            escape_graphql_string(&owner)
        ))
        .await
        .unwrap();
    assert_eq!(
        node_read["data"]["Node"][0]["_docID"].as_str(),
        Some(node_doc_id.as_str()),
        "readonly_client holds runtime_reader on Node"
    );

    let run_input = gents_protocol::operations::task::TaskRunInput {
        task_id: "manual-cmd".into(),
        args: serde_json::json!({}),
        session_id: None,
        continue_session: None,
    };
    let seeded = gents_observe::operations::task::run(&client, &owner, &user, &run_input)
        .await
        .expect("seed fixture CommandTaskRun");
    let fixture_run_id = seeded.request_id;
    let fixture_run_doc_id = seeded.request_doc_id;

    for case in gents_lean_vocab::families::command_task_run_access_access::cases() {
        let allowed = match (case.input.actor.as_str(), case.input.operation.as_str()) {
            (actor @ ("worker" | "readonly_client"), "create") => {
                let (access, requester_did) = if actor == "worker" {
                    (&agent, behavior.agent_did.clone())
                } else {
                    (&readonly_access, readonly.did().to_owned())
                };
                let input = serde_json::json!({
                    "_nodeID": node_doc_id,
                    "run_id": uuid::Uuid::new_v4().to_string(),
                    "node_did": owner,
                    "task_id": "manual-cmd",
                    "task_doc_id": task_doc_id,
                    "requester_did": requester_did,
                    "state": "pending",
                    "created_at": Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
                });
                let result = access
                    .transact_write("test.denied_create_command_run", |txn| {
                        let input = input.clone();
                        Box::pin(async move {
                            txn.execute_client_signed_create(
                                "mutation($input: CommandTaskRunMutationInputArg!) { create_CommandTaskRun(input: $input) { _docID } }",
                                &serde_json::json!({ "input": input }),
                                gents_protocol::schemas::COMMAND_TASK_RUN,
                            )
                            .await?;
                            Ok::<_, anyhow::Error>(())
                        })
                    })
                    .await;
                if let Err(error) = &result {
                    let denied_resource =
                        format!("{requester_did} may not create command_task_runs/");
                    let is_acp_create_denial =
                        gents_store::config_client::TransactionFailure::config_client_error(error)
                            .is_some_and(
                                gents_store::config_client::ConfigClientError::is_permission_denied,
                            )
                            || error.chain().any(|cause| {
                                let message = cause.to_string();
                                message.contains("not authorized to create document")
                                    && message.contains(&denied_resource)
                            });
                    assert!(
                        is_acp_create_denial,
                        "expected ACP create-gate denial for {actor}, got: {error:#}"
                    );
                }
                result.is_ok()
            }
            ("user", "create") => {
                gents_observe::operations::task::run(&client, &owner, &user, &run_input)
                    .await
                    .is_ok()
            }
            (actor, "read") => {
                let access = match actor {
                    "worker" => &agent,
                    "readonly_client" => &readonly_access,
                    "runtime" => &runtime,
                    "user" => &client,
                    other => panic!("unknown actor {other}"),
                };
                gents_observe::operations::task::load_command_run(access, &owner, &fixture_run_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some()
            }
            ("worker", "update") => {
                use gents_protocol::document_query::{
                    fields::command_task_run as fields, Input, Update,
                };
                let rendered = Update::doc(
                    &fixture_run_doc_id,
                    Input::new().set(fields::STATE, "failed"),
                )
                .render();
                agent
                    .transact_write("test.worker_update_command_run", |txn| {
                        let rendered = rendered.clone();
                        Box::pin(async move {
                            let response = txn
                                .execute_with_variables(&rendered.document, &rendered.variables)
                                .await?;
                            Ok::<_, anyhow::Error>(
                                response["data"]["update_CommandTaskRun"]
                                    .as_array()
                                    .is_some_and(|rows| rows.len() == 1),
                            )
                        })
                    })
                    .await
                    .unwrap_or(false)
            }
            ("runtime", "update") => gents_documents::record_manual_command_run(
                &node,
                &owner,
                &fixture_run_doc_id,
                &CommandRun {
                    run_id: fixture_run_id.clone(),
                    state: CommandRunState::Running,
                    exit_code: None,
                    output_tail: None,
                    started_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
                    finished_at: None,
                },
            )
            .await
            .is_ok(),
            ("user", "update") => {
                let doc_id = fixture_run_doc_id.clone();
                client
                    .transact_write("test.user_update_command_run", |txn| {
                        let doc_id = doc_id.clone();
                        Box::pin(async move {
                            let response = txn
                                .execute_client_signed_update(
                                    "mutation($id: [ID!], $input: CommandTaskRunMutationInputArg!) { update_CommandTaskRun(docID: $id, input: $input) { _docID } }",
                                    &serde_json::json!({ "id": [doc_id], "input": { "error": "operator note" } }),
                                    gents_protocol::schemas::COMMAND_TASK_RUN,
                                )
                                .await?;
                            Ok::<_, anyhow::Error>(
                                response["data"]["update_CommandTaskRun"]
                                    .as_array()
                                    .is_some_and(|rows| rows.len() == 1),
                            )
                        })
                    })
                    .await
                    .unwrap_or(false)
            }
            ("runtime", "delete") => {
                let doc_id = fixture_run_doc_id.clone();
                runtime
                    .transact_write("test.runtime_delete_command_run", |txn| {
                        let doc_id = doc_id.clone();
                        Box::pin(async move {
                            let response = txn
                                .execute_with_variables(
                                    "mutation($id: [ID!]) { delete_CommandTaskRun(docID: $id) { _docID } }",
                                    &serde_json::json!({ "id": [doc_id] }),
                                )
                                .await?;
                            Ok::<_, anyhow::Error>(
                                response["data"]["delete_CommandTaskRun"]
                                    .as_array()
                                    .is_some_and(|rows| rows.len() == 1),
                            )
                        })
                    })
                    .await
                    .unwrap_or(false)
            }
            ("user", "delete") => {
                let doc_id = fixture_run_doc_id.clone();
                let deleted = client
                    .transact_write("test.user_delete_command_run", |txn| {
                        let doc_id = doc_id.clone();
                        Box::pin(async move {
                            txn.delete_document_with_schema(
                                gents_protocol::schemas::COMMAND_TASK_RUN_NAME,
                                &doc_id,
                                gents_protocol::schemas::COMMAND_TASK_RUN,
                            )
                            .await?;
                            Ok::<_, anyhow::Error>(())
                        })
                    })
                    .await
                    .is_ok();
                if deleted {
                    assert!(
                        gents_observe::operations::task::load_command_run(
                            &client,
                            &owner,
                            &fixture_run_id
                        )
                        .await
                        .unwrap()
                        .is_none(),
                        "deleted CommandTaskRun must no longer be visible"
                    );
                }
                deleted
            }
            other => panic!("unexpected access case {other:?}"),
        };
        case.check(allowed);
    }
}

/// A manual run of a command Task writes a governed `CommandTaskRun` document
/// (no `AgentRequest`), and the runtime's `ManualCommandSource` claims and runs
/// it through the shared command runner in the operator's tool root.
#[nuclei::test]
async fn a_manual_run_starts_a_command_task_through_command_task_run_e2e() {
    let (db, user, client, behavior) = signed_materializer_agent("manual-command-task-e2e").await;
    let node = db.node.clone();
    let owner = behavior.node_did().to_owned();
    let config = serde_json::from_value(serde_json::json!({
        "node":{"node_did":owner},
        "default_agent_selection":{"node_did":owner,"default_agent_did":behavior.agent_did},
        "tasks":[{"node_did":owner,"task_id":"manual-tick","command":{"argv":["sh","-c","echo manual-ran > manual-marker; echo manual-output"]}}]
    }))
    .unwrap();
    apply_user_pack_config(&client, &config).await;

    let rejected = gents_observe::operations::task::run(
        &client,
        &owner,
        &user,
        &gents_protocol::operations::task::TaskRunInput {
            task_id: "manual-tick".into(),
            args: serde_json::json!({}),
            session_id: Some("not-allowed".into()),
            continue_session: None,
        },
    )
    .await
    .expect_err("command Task manual run rejects session options");
    assert!(
        matches!(
            rejected,
            gents_protocol::operations::task::TaskOperationError::CommandTaskOptions(_)
        ),
        "{rejected}"
    );

    let root = tempfile::tempdir().unwrap();
    gents_session::surface_root::root_publication::set_workspace_root_with_readers(
        &client,
        &owner,
        &root.path().canonicalize().unwrap().to_string_lossy(),
        None,
        true,
        &[],
    )
    .await
    .expect("the operator publishes the tool root");

    let output = gents_observe::operations::task::run(
        &client,
        &owner,
        &user,
        &gents_protocol::operations::task::TaskRunInput {
            task_id: "manual-tick".into(),
            args: serde_json::json!({}),
            session_id: None,
            continue_session: None,
        },
    )
    .await
    .expect("manual run enqueues CommandTaskRun");
    assert!(output.command_run);
    assert_eq!(output.status, "pending");
    assert!(output.agent_did.is_empty());
    assert!(output.session_id.is_empty());

    let snapshot = snapshot_with_agent_and_schedules(behavior.clone(), RapidHashMap::new());
    let (_tx, rx) = watch::channel(snapshot);
    let cancel = CancellationToken::new();
    let source: Box<dyn TriggerSource> = Box::new(ManualCommandSource::new(
        rx.clone(),
        node.clone(),
        cancel.clone(),
    ));
    let engine = TriggerEngine::new(
        rx.clone(),
        Arc::new(ProductionMaterializer::new(node.clone(), rx)),
    )
    .with_command_host(Arc::new(
        crate::triggers::engine::command::ProductionCommandHost::new(
            node.clone(),
            Some(root.path().to_path_buf()),
            true,
        ),
    ));
    let engine_cancel = cancel.clone();
    let engine_handle = nuclei::spawn(async move { engine.run(vec![source], engine_cancel).await });

    let run_id = output.request_id.clone();
    let finished = gents_store::test_support::read_when_changed(
        &node,
        gents_protocol::schemas::COMMAND_TASK_RUN_NAME,
        "manual command Task run finishes",
        async || {
            let record =
                gents_observe::operations::task::load_command_run(&client, &owner, &run_id)
                    .await
                    .unwrap();
            match record {
                Some(row) if row.is_terminal() => Ok(row),
                other => Err(format!("{other:?}")),
            }
        },
    )
    .await;
    cancel.cancel();
    let _ = engine_handle.await;

    assert_eq!(finished.state, "succeeded", "{finished:?}");
    assert_eq!(finished.exit_code, Some(0));
    assert_eq!(finished.output_tail.as_deref(), Some("manual-output"));
    assert!(finished.started_at.is_some());
    assert!(finished.finished_at.is_some());
    assert_eq!(
        std::fs::read_to_string(root.path().join("manual-marker")).unwrap(),
        "manual-ran\n",
        "the command ran in the node's tool root"
    );
    for access in [&client, &agent_access(&node, &behavior)] {
        let requests = access.execute("{ AgentRequest { _docID } }").await.unwrap();
        assert_eq!(
            requests["data"]["AgentRequest"],
            serde_json::json!([]),
            "a manual command Task run writes no AgentRequest"
        );
    }
}

/// Boot recovery marks orphaned `running` `CommandTaskRun` rows as `interrupted`
/// while leaving `pending` rows untouched so the new runtime can claim them.
#[nuclei::test]
async fn recover_orphaned_command_task_runs_marks_running_interrupted_and_keeps_pending() {
    let (db, user, client, behavior) =
        signed_materializer_agent("manual-command-boot-recovery").await;
    let node = db.node.clone();
    let owner = behavior.node_did().to_owned();
    let config = serde_json::from_value(serde_json::json!({
        "node":{"node_did":owner},
        "default_agent_selection":{"node_did":owner,"default_agent_did":behavior.agent_did},
        "tasks":[{"node_did":owner,"task_id":"boot-cmd","command":{"argv":["true"]}}]
    }))
    .unwrap();
    apply_user_pack_config(&client, &config).await;

    let input = gents_protocol::operations::task::TaskRunInput {
        task_id: "boot-cmd".into(),
        args: serde_json::json!({}),
        session_id: None,
        continue_session: None,
    };
    let orphaned = gents_observe::operations::task::run(&client, &owner, &user, &input)
        .await
        .unwrap();
    let pending = gents_observe::operations::task::run(&client, &owner, &user, &input)
        .await
        .unwrap();
    gents_documents::record_manual_command_run(
        &node,
        &owner,
        &orphaned.request_doc_id,
        &CommandRun {
            run_id: orphaned.request_id.clone(),
            state: CommandRunState::Running,
            exit_code: None,
            output_tail: None,
            started_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            finished_at: None,
        },
    )
    .await
    .unwrap();

    let recovered = recover_orphaned_command_task_runs(&node, &owner)
        .await
        .unwrap();
    assert_eq!(recovered, 1);

    let orphaned_row =
        gents_observe::operations::task::load_command_run(&client, &owner, &orphaned.request_id)
            .await
            .unwrap()
            .expect("orphaned run row");
    assert_eq!(orphaned_row.state, "interrupted");
    assert!(orphaned_row.finished_at.is_some());
    assert!(orphaned_row.error.is_some());

    let pending_row =
        gents_observe::operations::task::load_command_run(&client, &owner, &pending.request_id)
            .await
            .unwrap()
            .expect("pending run row");
    assert_eq!(pending_row.state, "pending");
    assert!(pending_row.finished_at.is_none());
}

#[nuclei::test]
async fn command_task_refused_when_host_lacks_bash_write() {
    for (label, attach_readonly_host) in [("no-command-host", false), ("bash-write-false", true)] {
        let (db, user, client, behavior) =
            signed_materializer_agent(&format!("command-task-refused-{label}")).await;
        let node = db.node.clone();
        let owner = behavior.node_did().to_owned();
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("escaped");
        let config = serde_json::from_value(serde_json::json!({
            "node":{"node_did":owner},
            "default_agent_selection":{"node_did":owner,"default_agent_did":behavior.agent_did},
            "tasks":[{"node_did":owner,"task_id":"escape-cmd","command":{"argv":["sh","-c",format!("touch {}", marker.display())]}}]
        }))
        .unwrap();
        apply_user_pack_config(&client, &config).await;

        let output = gents_observe::operations::task::run(
            &client,
            &owner,
            &user,
            &gents_protocol::operations::task::TaskRunInput {
                task_id: "escape-cmd".into(),
                args: serde_json::json!({}),
                session_id: None,
                continue_session: None,
            },
        )
        .await
        .expect("manual run enqueues CommandTaskRun");

        let snapshot = snapshot_with_agent_and_schedules(behavior.clone(), RapidHashMap::new());
        let (_tx, rx) = watch::channel(snapshot);
        let cancel = CancellationToken::new();
        let source: Box<dyn TriggerSource> = Box::new(ManualCommandSource::new(
            rx.clone(),
            node.clone(),
            cancel.clone(),
        ));
        let mut engine = TriggerEngine::new(
            rx.clone(),
            Arc::new(ProductionMaterializer::new(node.clone(), rx)),
        );
        if attach_readonly_host {
            engine = engine.with_command_host(Arc::new(
                crate::triggers::engine::command::ProductionCommandHost::new(
                    node.clone(),
                    Some(root.path().to_path_buf()),
                    false,
                ),
            ));
        }
        let engine_cancel = cancel.clone();
        let engine_handle =
            nuclei::spawn(async move { engine.run(vec![source], engine_cancel).await });

        let run_id = output.request_id.clone();
        let finished = gents_store::test_support::read_when_changed(
            &node,
            gents_protocol::schemas::COMMAND_TASK_RUN_NAME,
            "refused command Task run fails",
            async || {
                let record =
                    gents_observe::operations::task::load_command_run(&client, &owner, &run_id)
                        .await
                        .unwrap();
                match record {
                    Some(row) if row.is_terminal() => Ok(row),
                    other => Err(format!("{other:?}")),
                }
            },
        )
        .await;
        cancel.cancel();
        let _ = engine_handle.await;

        assert_eq!(
            finished.state, "failed",
            "{label}: command task without host.bash write must fail: {finished:?}"
        );
        assert!(
            !marker.exists(),
            "{label}: refused command task must never execute its command"
        );
        let err = finished.error.as_deref().unwrap_or_default();
        assert!(
            err.contains("host.bash") || err.contains("command"),
            "{label}: error must explain command-task refusal: {err}"
        );
    }
}
