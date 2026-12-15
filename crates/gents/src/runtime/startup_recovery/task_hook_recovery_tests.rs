use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gents_documents::{TaskHook, TaskHookPhase};
use gents_session::request::lifecycle::{ExecutionOrigin, RequestLifecycle, TriggerLineage};
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry;
use gents_tools::task_hooks::{
    recover_task_hook_records, HookCommandResult, RecordedHookAttempt, TaskHookRecord,
    TaskHookRecordStore,
};

pub(super) struct Fixture {
    pub(super) node: Arc<defra_node::Node>,
    identity: Arc<dyn NodeIdentity>,
    agent_identity: Arc<dyn NodeIdentity>,
    _db: gents_store::test_support::TestStore,
    user: KeyIdentity,
    owner_access: gents_store::config_client::ConfigAccess,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        let db = crate::support::trial_store("task-hook-recovery").await;
        let signed_home =
            gents_documents::test_support::SignedHome::enroll(db, "task-hook-recovery-user").await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, user, owner_access) = signed_home.into_parts();
        let node = db.node.clone();
        let identity = db.node_identity.clone();
        let agent_identity =
            gents_store::identity::resolve_agent_identity(identity.as_ref(), &binding).unwrap();
        Self {
            node,
            identity,
            agent_identity,
            _db: db,
            user,
            owner_access,
        }
    }

    pub(super) fn agent_access(&self) -> gents_store::config_client::ConfigAccess {
        gents_store::config_client::ConfigAccess::local_managed_agent(
            self.node.clone(),
            identity::Did::new(self.agent_identity.did()).unwrap(),
            self.agent_identity.as_ref(),
        )
        .unwrap()
    }

    fn did(&self) -> &str {
        self.identity.did()
    }

    async fn other_agent(&self) -> Arc<dyn NodeIdentity> {
        let user = identity::Did::new(self.user.did()).unwrap();
        let binding = gents_store::identity::provision_agent_identity_authorized(
            &self.node,
            self.identity.as_ref(),
            &user,
        )
        .await
        .unwrap();
        gents_inference::test_support::install_test_agent_binding_with_access(
            self.did(),
            "other hook agent",
            &binding,
            &self.owner_access,
        )
        .await;
        gents_store::identity::resolve_agent_identity(self.identity.as_ref(), &binding).unwrap()
    }

    pub(super) async fn claimed(&self, lease: Duration) -> RequestLifecycle {
        let mut lifecycle = RequestLifecycle::materialize_pending_with_execution_binding(
            self.node.clone(),
            self.agent_identity.did(),
            self.identity.clone(),
            "run the task",
            gents_session::request::lifecycle::ExecutionBinding {
                deadline_duration_secs: 60,
                execution_origin: ExecutionOrigin::Interactive,
                backend_id: "task-hook-recovery".into(),
                operator_tool_root: None,
            },
            TriggerLineage::default(),
            Some(self.agent_identity.clone()),
        )
        .await
        .unwrap();
        lifecycle.set_execution_lease_duration(lease);
        lifecycle.claim_with_identity().await.unwrap();
        lifecycle
    }

    /// POST-failure diagnostic: read-after-the-fact snapshot of selected
    /// persisted request lifecycle fields for the failing request. Uses the
    /// existing safe bounded query pattern (single-row filter on _docID,
    /// narrow serde_json::Value projection following the request_state
    /// lookup in tool_call_lifecycle/query.rs) and emits ONLY the explicit
    /// selected fields — never a full row dump. Sanitized by construction:
    /// lifecycle/generation/deadline tokens and wall time only — no message
    /// content, identities, secrets, or full row dumps. NOT atomic guard
    /// evidence: the row is read after the failure and may have changed.
    /// The whole snapshot future is capped at 1s (best-effort diagnostic cap
    /// only; no lease/test budget increase, no retries): on timeout a marker
    /// is returned and the original begin error stays in the panic.
    async fn post_failure_request_snapshot(&self, request_doc_id: &str) -> String {
        let snapshot_started = chrono::Utc::now();
        let escaped = gents_store::graphql::escape_graphql_string(request_doc_id);
        let query_future = async {
            let response = self.agent_access().execute(&format!(
                r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}, limit: 1) {{ lifecycle_state execution_generation execution_lease_expires_at execution_lease_secs }} }}"#
            )).await.map_err(|_| ())?;
            let rows = response
                .pointer("/data/AgentRequest")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok(rows.first().and_then(project_request_row))
        };
        let snapshot = render_snapshot(
            snapshot_started,
            nuclei::time::timeout(std::time::Duration::from_secs(1), query_future)
                .await
                .map_err(|_| ()),
        );
        snapshot
    }

    async fn abandoned_request(&self, interrupt_requested: bool) -> String {
        let claim_started = std::time::Instant::now();
        let mut lifecycle = self.claimed(Duration::from_secs(60)).await;
        let writer = gents_session::request::streaming::DefraStreamWriter::new_for_lifecycle(
            self.node.clone(),
            &lifecycle,
            Duration::ZERO,
        )
        .unwrap();
        if let Err(begin_error) = lifecycle.begin_owned_execution(&writer).await {
            let expected_generation = lifecycle
                .execution_generation()
                .unwrap_or("<none>")
                .to_string();
            let elapsed = claim_started.elapsed();
            let request_doc_id = lifecycle.request().doc_id.clone();
            let post_failure_snapshot = self.post_failure_request_snapshot(&request_doc_id).await;
            panic!(
                "begin_owned_execution failed in abandoned_request fixture: {begin_error}; \
                 expected execution generation: {expected_generation}; \
                 monotonic claim-through-begin elapsed: {elapsed:?}; \
                 POST-failure request snapshot (not atomic guard evidence): {post_failure_snapshot}"
            );
        }
        let doc_id = lifecycle.request().doc_id.clone();
        if interrupt_requested {
            gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
                &self.agent_access(),
                &doc_id,
                self.did(),
                Some(self.agent_identity.did()),
            )
            .await
            .unwrap();
        }
        drop(lifecycle);
        let agent_access = self.agent_access();
        gents_store::test_support::read_when_changed(
            &agent_access,
            "AgentRequest",
            "dropping the owner must relinquish its execution lease",
            async || {
                let response = agent_access
                    .execute(&format!(
                        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ execution_lease_expires_at }} }}"#,
                        gents_store::graphql::escape_graphql_string(&doc_id)
                    ))
                    .await
                    .unwrap();
                let row = response["data"]["AgentRequest"]
                    .as_array()
                    .unwrap()
                    .first()
                    .expect("abandoned request");
                let expiry = chrono::DateTime::parse_from_rfc3339(
                    row["execution_lease_expires_at"].as_str().unwrap(),
                )
                .unwrap();
                if expiry < chrono::Utc::now() {
                    Ok(())
                } else {
                    Err(format!("lease expiry {expiry} still >= now"))
                }
            },
        )
        .await;
        doc_id
    }

    async fn request_state(&self, doc_id: &str) -> String {
        let response = self.agent_access().execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 1) {{ lifecycle_state }} }}"#,
            gents_store::graphql::escape_graphql_string(doc_id),
        )).await.unwrap();
        let row = response["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .first()
            .expect("request row");
        row["lifecycle_state"].as_str().unwrap().to_owned()
    }
}

fn logging_hook(generated: &TaskHook, log: &Path, code: i64) -> TaskHook {
    TaskHook {
        hook_id: generated.hook_id.clone(),
        phase: generated.phase,
        command: vec![
            "sh".into(),
            "-c".into(),
            format!(
                "printf '%s\\n' {} >> {}; exit {code}",
                generated.hook_id,
                log.display()
            ),
        ],
        timeout_secs: generated.timeout_secs,
        skip_exit_codes: generated.skip_exit_codes.clone(),
    }
}

fn recorded(
    result: &gents_lean_vocab::families::task_hooks_contracts_recovery::CommandResultWire,
) -> Option<HookCommandResult> {
    match result.kind.as_str() {
        "exited" => Some(HookCommandResult::Exited { code: result.code }),
        "launch_failed" => Some(HookCommandResult::LaunchFailed),
        "timed_out" => Some(HookCommandResult::TimedOut),
        "interrupted" => None,
        other => panic!("unmodeled command result {other:?}"),
    }
}

fn hooks_admitted(task_id: &str, hooks: &[TaskHook]) -> bool {
    gents_documents::Task {
        emit_outcome: false,
        outcome_readers: Vec::new(),
        node_did: "did:key:z6MkTaskHookRecovery".to_string(),
        task_id: task_id.to_string(),
        display_name: None,
        description: None,
        agent_did: "agent-1".to_string(),
        prompt_template: "run the task".to_string(),
        goal_objective_template: None,
        goal_token_budget: None,
        goal_max_infrastructure_retries: None,
        hooks: hooks.to_vec(),
        command: None,
        enabled: true,
        output_schema_ref: None,
        created_at: None,
        updated_at: None,
        tags: Vec::new(),
    }
    .validate()
    .is_ok()
}

fn modeled_hook(
    hook: &gents_lean_vocab::families::task_hooks_contracts_recovery::TaskHook<TaskHookPhase>,
) -> TaskHook {
    TaskHook {
        hook_id: hook.hook_id.clone(),
        phase: hook.phase,
        command: hook.command.clone(),
        timeout_secs: hook.timeout_secs,
        skip_exit_codes: hook.skip_exit_codes.clone(),
    }
}

async fn persist_crashed(store: &TaskHookRecordStore, record: TaskHookRecord) {
    let handle = store.begin(record).expect("claim the record");
    handle
        .work_started()
        .await
        .expect("write the crashed execution's record");
}

fn record(
    doc_id: &str,
    name: &str,
    did: &str,
    agent_did: &str,
    cwd: &Path,
    hooks: Vec<TaskHook>,
    attempts: Vec<RecordedHookAttempt>,
) -> TaskHookRecord {
    TaskHookRecord {
        request_doc_id: doc_id.to_owned(),
        request_id: name.to_owned(),
        node_did: did.to_owned(),
        agent_did: agent_did.to_owned(),
        cwd: cwd.to_path_buf(),
        host_bash_write: true,
        root_guard: None,
        hooks,
        attempts,
    }
}

fn log_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[nuclei::test]
async fn generated_task_hook_recovery_cases_drive_startup_recovery_and_host_records() {
    let fixture = Fixture::new().await;
    for case in
        gents_lean_vocab::families::task_hooks_contracts_recovery::cases::<TaskHookPhase, String>()
    {
        let input = &case.input;
        let dir = tempfile::tempdir().expect("case directory");
        let log = dir.path().join("cleanup.log");
        let doc_id = fixture.abandoned_request(input.interrupt_requested).await;
        let store = TaskHookRecordStore::durable(dir.path().join("task-hooks"));
        let hooks: Vec<TaskHook> = input.hooks.iter().map(modeled_hook).collect();
        let admitted = hooks_admitted(&input.name, &hooks);
        if input.started {
            let logged = hooks
                .iter()
                .map(|hook| {
                    let code = input
                        .script
                        .iter()
                        .find(|entry| entry.hook_id == hook.hook_id)
                        .map(
                            |entry| match (entry.result.kind.as_str(), entry.result.code) {
                                ("exited", Some(code)) => code,
                                other => panic!("{}: unsupported script {other:?}", input.name),
                            },
                        )
                        .unwrap_or(0);
                    logging_hook(hook, &log, code)
                })
                .collect();
            let attempts = input
                .observed
                .iter()
                .map(|observed| RecordedHookAttempt {
                    hook_id: observed.hook_id.clone(),
                    process: None,
                    result: recorded(&observed.result),
                })
                .collect();
            persist_crashed(
                &store,
                record(
                    &doc_id,
                    &input.name,
                    fixture.did(),
                    fixture.agent_identity.did(),
                    dir.path(),
                    logged,
                    attempts,
                ),
            )
            .await;
        }
        let restarted = BackgroundExecutionRegistry::default()
            .with_task_hook_records(dir.path().join("task-hooks"));
        let outcome =
            crate::runtime::startup_recovery::run_startup_recovery_with_executions_and_identities(
                &fixture.node,
                fixture.did(),
                std::slice::from_ref(&fixture.agent_identity),
                &restarted,
            )
            .await;
        let report = outcome.task_hooks.expect("task hook recovery");
        restarted.task_hook_records().wait_for_recoveries().await;
        assert_eq!(report, usize::from(input.started), "{}", input.name);
        let request_state = fixture.request_state(&doc_id).await;
        let remaining = log_lines(&log);
        assert!(
            restarted.task_hook_records().list().is_empty(),
            "{}: a recovered record must be forgotten",
            input.name
        );

        let again =
            crate::runtime::startup_recovery::run_startup_recovery_with_executions_and_identities(
                &fixture.node,
                fixture.did(),
                std::slice::from_ref(&fixture.agent_identity),
                &restarted,
            )
            .await;
        assert!(again.task_hooks.expect("second pass") == 0);
        restarted.task_hook_records().wait_for_recoveries().await;
        assert_eq!(
            log_lines(&log),
            remaining,
            "{}: cleanup ran twice",
            input.name
        );
        case.check(
            gents_lean_vocab::families::task_hooks_contracts_recovery::RecoveryOutput {
                admitted,
                remaining,
                request_state,
            },
        );
    }
}

#[nuclei::test]
async fn generated_task_hook_sweep_cases_drive_the_record_sweep() {
    let fixture = Fixture::new().await;
    for case in gents_lean_vocab::families::recovery_sweeps_task_hook::cases() {
        let input = &case.input;
        let observation = input.task_hook_observation.as_str();
        let resolved = matches!(observation, "terminal" | "hidden" | "unavailable");
        let hidden_agent = if observation == "hidden" {
            Some(fixture.other_agent().await)
        } else {
            None
        };
        let selected_agent = hidden_agent.as_ref().unwrap_or(&fixture.agent_identity);
        let live = input.execution_registered;
        let dir = tempfile::tempdir().expect("case directory");
        let log = dir.path().join("cleanup.log");
        let (doc_id, owner) = if resolved {
            (fixture.abandoned_request(false).await, None)
        } else {
            let owner = fixture.claimed(Duration::from_secs(60)).await;
            (owner.request().doc_id.clone(), Some(owner))
        };
        if resolved {
            RequestLifecycle::recover_all_with_identities(
                &fixture.node,
                fixture.did(),
                std::slice::from_ref(&fixture.agent_identity),
            )
            .await
            .unwrap();
        }
        if observation == "hidden" {
            let state: gents_protocol::request_lifecycle::RequestLifecycleState =
                serde_json::from_value(fixture.request_state(&doc_id).await.into()).unwrap();
            assert!(
                state.is_terminal(),
                "the owning Agent sees a terminal request"
            );
            let hidden_access = gents_store::config_client::ConfigAccess::local_managed_agent(
                fixture.node.clone(),
                identity::Did::new(selected_agent.did()).unwrap(),
                selected_agent.as_ref(),
            )
            .unwrap();
            let escaped = gents_store::graphql::escape_graphql_string(&doc_id);
            let response = hidden_access.execute(&format!(
                r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{escaped}" }} }}, limit: 2) {{ _docID }} }}"#,
            )).await.unwrap();
            assert!(
                response["data"]["AgentRequest"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "another held Agent must not observe the terminal request"
            );
        }
        let store = TaskHookRecordStore::default();
        let handle = store
            .begin(record(
                &doc_id,
                &input.name,
                fixture.did(),
                selected_agent.did(),
                dir.path(),
                vec![logging_hook(
                    &generated("sweep", TaskHookPhase::Finally),
                    &log,
                    0,
                )],
                Vec::new(),
            ))
            .unwrap();
        handle.work_started().await.unwrap();
        let held = live.then_some(handle);
        assert_eq!(
            if store.list().is_empty() {
                "released"
            } else {
                "running"
            },
            input.pre_state,
            "{}",
            input.name
        );
        let identities: &[Arc<dyn NodeIdentity>] = if observation == "unavailable" {
            &[]
        } else {
            std::slice::from_ref(selected_agent)
        };
        let first = recover_task_hook_records(&fixture.node, fixture.did(), identities, &store)
            .await
            .unwrap();
        store.wait_for_recoveries().await;
        let terminal_state = if store.list().is_empty() {
            "released"
        } else {
            "running"
        };
        let second = recover_task_hook_records(&fixture.node, fixture.did(), identities, &store)
            .await
            .unwrap();
        store.wait_for_recoveries().await;
        assert_eq!(log_lines(&log).len(), first + second, "{}", input.name);
        drop(held);
        drop(owner);
        case.check(
            gents_lean_vocab::families::recovery_sweeps_task_hook::Swept {
                terminal_state: terminal_state.to_owned(),
                measure_before: u64::try_from(first).expect("a recovery count fits u64"),
                measure_after: u64::try_from(second).expect("a recovery count fits u64"),
            },
        );
    }
}

fn generated(hook_id: &str, phase: TaskHookPhase) -> TaskHook {
    TaskHook {
        hook_id: hook_id.into(),
        phase,
        command: Vec::new(),
        timeout_secs: Some(30),
        skip_exit_codes: Vec::new(),
    }
}

#[cfg(unix)]
#[nuclei::test]
async fn recovery_stops_a_surviving_hook_command_before_cleanup() {
    use gents_session::exec::ownership::test_support::OwnedTestProcess;
    use gents_session::exec::ownership::ProcessObservation;

    let fixture = Fixture::new().await;
    let dir = tempfile::tempdir().expect("case directory");
    let log = dir.path().join("cleanup.log");
    let doc_id = fixture.abandoned_request(false).await;
    let survivor = OwnedTestProcess::spawn(None).await;
    let records = dir.path().join("task-hooks");
    persist_crashed(
        &TaskHookRecordStore::durable(records.clone()),
        record(
            &doc_id,
            "surviving",
            fixture.did(),
            fixture.agent_identity.did(),
            dir.path(),
            vec![
                logging_hook(&generated("prepare", TaskHookPhase::Before), &log, 0),
                logging_hook(&generated("sweep", TaskHookPhase::Finally), &log, 0),
            ],
            vec![RecordedHookAttempt {
                hook_id: "prepare".into(),
                process: Some(survivor.identity.clone()),
                result: None,
            }],
        ),
    )
    .await;
    assert_eq!(survivor.identity.observe(), ProcessObservation::Running);

    let restarted = BackgroundExecutionRegistry::default().with_task_hook_records(records);
    let outcome =
        crate::runtime::startup_recovery::run_startup_recovery_with_executions_and_identities(
            &fixture.node,
            fixture.did(),
            std::slice::from_ref(&fixture.agent_identity),
            &restarted,
        )
        .await;
    assert_eq!(outcome.task_hooks.unwrap(), 1);
    restarted.task_hook_records().wait_for_recoveries().await;
    assert_ne!(survivor.identity.observe(), ProcessObservation::Running);
    assert_eq!(log_lines(&log), vec!["sweep".to_string()]);
    assert!(restarted.task_hook_records().list().is_empty());
}

#[nuclei::test]
async fn shutdown_during_recovered_cleanup_keeps_only_the_unlaunched_cleanup() {
    let fixture = Fixture::new().await;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().expect("case directory");
    let log = dir.path().join("cleanup.log");
    let started = dir.path().join("first-started.fifo");
    let started_c = std::ffi::CString::new(started.as_os_str().as_bytes()).unwrap();
    // SAFETY: `started_c` is a NUL-terminated path valid through mkfifo.
    assert_eq!(unsafe { libc::mkfifo(started_c.as_ptr(), 0o600) }, 0);
    struct UnblockFifo(std::path::PathBuf);
    impl Drop for UnblockFifo {
        fn drop(&mut self) {
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&self.0);
        }
    }
    let _unblock = UnblockFifo(started.clone());
    let doc_id = fixture.abandoned_request(false).await;
    let records = dir.path().join("task-hooks");
    let mut held = logging_hook(&generated("first", TaskHookPhase::Finally), &log, 0);
    held.command = vec![
        "sh".into(),
        "-c".into(),
        format!(
            "printf 'first\\n' >> {}; printf 'started\\n' > {}; exec sleep 30",
            log.display(),
            started.display()
        ),
    ];
    persist_crashed(
        &TaskHookRecordStore::durable(records.clone()),
        record(
            &doc_id,
            "shutdown",
            fixture.did(),
            fixture.agent_identity.did(),
            dir.path(),
            vec![
                held,
                logging_hook(&generated("second", TaskHookPhase::Finally), &log, 0),
            ],
            Vec::new(),
        ),
    )
    .await;

    let running = BackgroundExecutionRegistry::default().with_task_hook_records(records.clone());
    let outcome =
        crate::runtime::startup_recovery::run_startup_recovery_with_executions_and_identities(
            &fixture.node,
            fixture.did(),
            std::slice::from_ref(&fixture.agent_identity),
            &running,
        )
        .await;
    assert_eq!(outcome.task_hooks.unwrap(), 1);
    let started_reader = started.clone();
    nuclei::time::timeout(
        Duration::from_secs(20),
        nuclei::task::spawn_blocking(move || std::fs::read_to_string(&started_reader)),
    )
    .await
    .expect("recovered cleanup started")
    .expect("read started fifo");
    nuclei::time::timeout(
        Duration::from_secs(20),
        running.task_hook_records().shutdown(),
    )
    .await
    .expect("shutdown awaits recovered cleanup");

    let left = running.task_hook_records().list();
    assert_eq!(left.len(), 1, "unlaunched cleanup stays recorded");
    assert_eq!(
        left[0]
            .attempts
            .iter()
            .map(|attempt| (attempt.hook_id.as_str(), attempt.result.clone()))
            .collect::<Vec<_>>(),
        vec![("first", Some(HookCommandResult::Interrupted))]
    );

    let restarted = BackgroundExecutionRegistry::default().with_task_hook_records(records);
    crate::runtime::startup_recovery::run_startup_recovery_with_executions_and_identities(
        &fixture.node,
        fixture.did(),
        std::slice::from_ref(&fixture.agent_identity),
        &restarted,
    )
    .await;
    restarted.task_hook_records().wait_for_recoveries().await;
    assert_eq!(log_lines(&log), vec!["first", "second"]);
    assert!(restarted.task_hook_records().list().is_empty());
}

#[nuclei::test]
async fn recovered_cleanup_outside_an_admitted_root_is_refused() {
    let fixture = Fixture::new().await;
    let dir = tempfile::tempdir().expect("case directory");
    let log = dir.path().join("cleanup.log");
    let ceiling = tempfile::tempdir().expect("admitted ceiling");
    let cases = [
        ("removed-cwd", dir.path().join("removed"), None),
        (
            "root-outside-ceiling",
            dir.path().to_path_buf(),
            Some(
                gents_session::surface_root::root_admission::RootExecutionGuard {
                    agent_did: fixture.agent_identity.did().to_owned(),
                    selected_root: Some(dir.path().to_path_buf()),
                    ceiling_root: Some(ceiling.path().to_path_buf()),
                    node_home: None,
                },
            ),
        ),
    ];
    for (name, cwd, root_guard) in cases {
        if let Some(guard) = &root_guard {
            assert!(
                guard
                    .validate(&fixture.node, fixture.agent_identity.as_ref())
                    .await
                    .is_err(),
                "{name}: the root owner must refuse this root"
            );
        }
        let doc_id = fixture.abandoned_request(false).await;
        let store = TaskHookRecordStore::durable(dir.path().join(format!("records-{name}")));
        persist_crashed(
            &store,
            TaskHookRecord {
                root_guard,
                ..record(
                    &doc_id,
                    name,
                    fixture.did(),
                    fixture.agent_identity.did(),
                    &cwd,
                    vec![logging_hook(
                        &generated("sweep", TaskHookPhase::Finally),
                        &log,
                        0,
                    )],
                    Vec::new(),
                )
            },
        )
        .await;
        RequestLifecycle::recover_all_with_identities(
            &fixture.node,
            fixture.did(),
            std::slice::from_ref(&fixture.agent_identity),
        )
        .await
        .unwrap();
        if name == "root-outside-ceiling" {
            let unavailable = recover_task_hook_records(&fixture.node, fixture.did(), &[], &store)
                .await
                .unwrap();
            assert_eq!(unavailable, 0);
            store.wait_for_recoveries().await;
            assert_eq!(
                store.list().len(),
                1,
                "missing identity must retain the guarded record"
            );
        }
        let report = recover_task_hook_records(
            &fixture.node,
            fixture.did(),
            std::slice::from_ref(&fixture.agent_identity),
            &store,
        )
        .await
        .unwrap();
        assert_eq!(report, 1, "{name}");
        store.wait_for_recoveries().await;
        assert!(
            log_lines(&log).is_empty(),
            "{name}: cleanup ran outside its root"
        );
        assert!(
            store.list().is_empty(),
            "{name}: the refused record is dropped"
        );
    }
}

/// Pure projection of one persisted AgentRequest row onto the snapshot's
/// selected fields. Used by the live query path AND the projection tests.
/// Emits ONLY the explicitly selected fields; any other keys present in the
/// row (identities, secrets, message content, unknown future fields) are
/// ignored and never rendered.
type RequestRowProjection = (Option<String>, Option<String>, Option<String>, Option<i64>);

fn project_request_row(row: &serde_json::Value) -> Option<RequestRowProjection> {
    Some((
        row.get("lifecycle_state")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        row.get("execution_generation")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        row.get("execution_lease_expires_at")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        row.get("execution_lease_secs")
            .and_then(serde_json::Value::as_i64),
    ))
}

/// Pure rendering of the POST-failure snapshot result, separated so the
/// formatting branches (selected fields / missing row / query failure / 1s
/// timeout marker) are testable without a node process. `result` is the
/// outer timeout result (Err = 1s cap hit); the inner value is the query
/// outcome. Emits only the explicitly selected fields — never a full row.
fn render_snapshot(
    snapshot_started: chrono::DateTime<chrono::Utc>,
    result: Result<Result<Option<RequestRowProjection>, ()>, ()>,
) -> String {
    match result {
        Ok(Ok(Some((lifecycle_state, generation, expires_at, lease_secs)))) => format!(
            "snapshot_started_at={}; lifecycle_state={}; execution_generation={}; \
             execution_lease_expires_at={}; execution_lease_secs={}",
            snapshot_started.to_rfc3339(),
            lifecycle_state.unwrap_or_else(|| "<missing>".to_string()),
            generation.unwrap_or_else(|| "<missing>".to_string()),
            expires_at.unwrap_or_else(|| "<missing>".to_string()),
            lease_secs
                .map(|secs| secs.to_string())
                .unwrap_or_else(|| "<missing>".to_string()),
        ),
        Ok(Ok(None)) => "request row missing at snapshot time".to_string(),
        Ok(Err(())) => "<snapshot query failed>".to_string(),
        Err(()) => "<snapshot timed out after 1s>".to_string(),
    }
}

#[cfg(test)]
mod render_snapshot_tests {
    use super::{project_request_row, render_snapshot};
    use chrono::TimeZone;

    fn ts() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc.with_ymd_and_hms(2026, 5, 20, 12, 0, 0).unwrap()
    }

    #[test]
    fn renders_selected_fields_only() {
        let rendered = render_snapshot(
            ts(),
            Ok(Ok(Some((
                Some("running".to_string()),
                Some("gen-7".to_string()),
                Some("2026-05-20T12:00:01Z".to_string()),
                Some(1),
            )))),
        );
        assert!(rendered.contains("snapshot_started_at=2026-05-20T12:00:00"));
        assert!(rendered.contains("lifecycle_state=running"));
        assert!(rendered.contains("execution_generation=gen-7"));
        assert!(rendered.contains("execution_lease_expires_at=2026-05-20T12:00:01Z"));
        assert!(rendered.contains("execution_lease_secs=1"));
        assert!(!rendered.contains("request_id"));
    }

    #[test]
    fn projects_realistic_row_without_request_id_and_ignores_sensitive_keys() {
        // Realistic full AgentRequest row shape WITHOUT request_id in the
        // projection, plus extra sensitive/unknown keys that must never be
        // rendered.
        let row = serde_json::json!({
            "_docID": "agent-request-doc-1",
            "lifecycle_state": "claimed",
            "execution_generation": "gen-9",
            "execution_lease_expires_at": "2026-05-20T12:00:01.5Z",
            "execution_lease_secs": 1,
            "requester_did": "did:key:secret-owner",
            "session_id": "session-secret",
            "messages": [{"role": "user", "content": "sensitive"}],
            "future_unknown_field": {"nested": "payload"}
        });
        let (lifecycle_state, generation, expires_at, lease_secs) =
            project_request_row(&row).expect("row projects");
        assert_eq!(lifecycle_state.as_deref(), Some("claimed"));
        assert_eq!(generation.as_deref(), Some("gen-9"));
        assert_eq!(expires_at.as_deref(), Some("2026-05-20T12:00:01.5Z"));
        assert_eq!(lease_secs, Some(1));
        // Rendered output must contain none of the ignored sensitive keys.
        let rendered = render_snapshot(
            ts(),
            Ok(Ok(Some((
                lifecycle_state,
                generation,
                expires_at,
                lease_secs,
            )))),
        );
        assert!(!rendered.contains("requester_did"));
        assert!(!rendered.contains("session-secret"));
        assert!(!rendered.contains("sensitive"));
        assert!(!rendered.contains("future_unknown_field"));
        assert!(!rendered.contains("agent-request-doc-1"));
    }

    #[test]
    fn renders_missing_fields_and_missing_row() {
        let partial = render_snapshot(ts(), Ok(Ok(Some((None, None, None, None)))));
        assert!(partial.contains("lifecycle_state=<missing>"));
        assert!(partial.contains("execution_lease_secs=<missing>"));

        let absent = render_snapshot(ts(), Ok(Ok(None)));
        assert_eq!(absent, "request row missing at snapshot time");
    }

    #[test]
    fn renders_query_failure_and_timeout_markers() {
        let failed = render_snapshot(ts(), Ok(Err(())));
        assert_eq!(failed, "<snapshot query failed>");

        let timed_out = render_snapshot(ts(), Err(()));
        assert_eq!(timed_out, "<snapshot timed out after 1s>");
    }
}
