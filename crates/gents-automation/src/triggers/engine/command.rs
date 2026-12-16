//! Command Tasks: a fire runs the Task's host command on the Node through the
//! task-hook runner. It writes no AgentRequest and starts no model turn; the
//! run is recorded on the Trigger that fired it (`Trigger.last_run`).

use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use nuclei::sync::watch;
use rapidhash::RapidHashMap;

use gents_documents::task_delivery::{validate_command_delivery, TriggerKind};
use gents_documents::{
    CommandRun, CommandRunState, ConcurrencyMode, TaskCommand, TaskHook, TaskHookPhase,
};
use gents_tools::task_hooks::{
    HookCommandResult, ManagedTaskHookExec, TaskHookCancellation, TaskHookExec,
};

use super::{FireIntent, FireResult, TriggerEngine, SERIAL_BUSY};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Lean `Triggers.CommandRun.Admission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandAdmission {
    Start,
    SkipBusy,
    SupersedeThenStart,
    RefuseQueued,
}

/// Lean `Triggers.CommandRun.admit`.
pub fn admit_command(concurrency: ConcurrencyMode, running: bool) -> CommandAdmission {
    match (concurrency, running) {
        (ConcurrencyMode::QueuedSerial, _) => CommandAdmission::RefuseQueued,
        (ConcurrencyMode::Serial, true) => CommandAdmission::SkipBusy,
        (ConcurrencyMode::LatestOnly, true) => CommandAdmission::SupersedeThenStart,
        (ConcurrencyMode::Parallel, _)
        | (ConcurrencyMode::Serial, false)
        | (ConcurrencyMode::LatestOnly, false) => CommandAdmission::Start,
    }
}

/// Lean `Triggers.CommandRun.ManualRunState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualRunState {
    Pending,
    Running,
    Succeeded,
    Failed,
    TimedOut,
    Interrupted,
}

impl ManualRunState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => CommandRunState::Running.as_str(),
            Self::Succeeded => CommandRunState::Succeeded.as_str(),
            Self::Failed => CommandRunState::Failed.as_str(),
            Self::TimedOut => CommandRunState::TimedOut.as_str(),
            Self::Interrupted => CommandRunState::Interrupted.as_str(),
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        if raw == "pending" {
            return Some(Self::Pending);
        }
        CommandRunState::parse(raw).map(|state| match state {
            CommandRunState::Running => Self::Running,
            CommandRunState::Succeeded => Self::Succeeded,
            CommandRunState::Failed => Self::Failed,
            CommandRunState::TimedOut => Self::TimedOut,
            CommandRunState::Interrupted => Self::Interrupted,
        })
    }
}

/// Lean `Triggers.CommandRun.ManualTaskState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualTaskState {
    Missing,
    Disabled,
    NotCommand,
    EnabledCommand,
}

/// Lean `Triggers.CommandRun.ManualClaimDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualClaimDecision {
    Ignore,
    Fail,
    ClaimAndRun,
}

/// Lean `Triggers.CommandRun.manualClaimDecision`.
pub fn manual_claim_decision(
    state: ManualRunState,
    matches_local_node: bool,
    task: ManualTaskState,
) -> ManualClaimDecision {
    match (state, matches_local_node, task) {
        (ManualRunState::Pending, true, ManualTaskState::EnabledCommand) => {
            ManualClaimDecision::ClaimAndRun
        }
        (ManualRunState::Pending, true, _) => ManualClaimDecision::Fail,
        _ => ManualClaimDecision::Ignore,
    }
}

/// Lean `Triggers.CommandRun.BootRecoveryDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootRecoveryDecision {
    Ignore,
    MarkInterrupted,
}

/// Lean `Triggers.CommandRun.bootRecoveryDecision`.
pub fn boot_recovery_decision(
    state: ManualRunState,
    matches_local_node: bool,
) -> BootRecoveryDecision {
    match (state, matches_local_node) {
        (ManualRunState::Running, true) => BootRecoveryDecision::MarkInterrupted,
        _ => BootRecoveryDecision::Ignore,
    }
}

/// Target `CommandTaskRun` document for a manual command-Task fire.
#[derive(Debug, Clone)]
pub struct ManualCommandRunTarget {
    pub run_id: String,
    pub run_doc_id: String,
}

/// What a command fire needs from the Node: the folder it runs in and the
/// Trigger or `CommandTaskRun` documents it records on.
pub trait CommandHost: Send + Sync {
    /// Whether the host's process tool ceiling permits unrestricted `host.bash` write access.
    fn allows_bash_write(&self) -> bool;

    /// The folder the command runs in, checked against WorkspaceRoot policy
    /// at each launch.
    fn command_root(&self) -> BoxFuture<'_, anyhow::Result<PathBuf>>;

    fn record_run<'a>(
        &'a self,
        node_did: &'a str,
        trigger_id: &'a str,
        run: &'a CommandRun,
    ) -> BoxFuture<'a, anyhow::Result<()>>;

    fn record_manual_run<'a>(
        &'a self,
        node_did: &'a str,
        run_doc_id: &'a str,
        run: &'a CommandRun,
    ) -> BoxFuture<'a, anyhow::Result<()>>;

    fn stop_for_budget<'a>(
        &'a self,
        node_did: &'a str,
        trigger_id: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<()>>;

    /// Verify that `task_id` is authorized to launch a host command (Lean
    /// `SelfConfig.TenantToolsCeiling.decideTaskLaunch`): refuses any tenant-
    /// scoped Task or Task authored by a non-Node-admin. Fails closed by
    /// default so new hosts must explicitly authorize task launches.
    fn check_task_launch_allowed<'a>(
        &'a self,
        _node_did: &'a str,
        _task_id: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

/// Runs commands in the operator's tool root and records on the Node's own
/// Trigger and `CommandTaskRun` rows.
pub(crate) struct ProductionCommandHost {
    node: Arc<defra_node::Node>,
    ceiling_root: Option<PathBuf>,
    allows_bash_write: bool,
}

impl ProductionCommandHost {
    pub(crate) fn new(
        node: Arc<defra_node::Node>,
        ceiling_root: Option<PathBuf>,
        allows_bash_write: bool,
    ) -> Self {
        Self {
            node,
            ceiling_root,
            allows_bash_write,
        }
    }
}

impl CommandHost for ProductionCommandHost {
    fn allows_bash_write(&self) -> bool {
        self.allows_bash_write
    }

    fn command_root(&self) -> BoxFuture<'_, anyhow::Result<PathBuf>> {
        if !self.allows_bash_write {
            return Box::pin(async {
                anyhow::bail!("command Tasks require host.bash write access")
            });
        }
        Box::pin(
            gents_session::surface_root::root_admission::node_command_root(
                &self.node,
                self.ceiling_root.as_deref(),
            ),
        )
    }

    fn record_run<'a>(
        &'a self,
        node_did: &'a str,
        trigger_id: &'a str,
        run: &'a CommandRun,
    ) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(gents_documents::record_trigger_command_run(
            &self.node, node_did, trigger_id, run,
        ))
    }

    fn record_manual_run<'a>(
        &'a self,
        node_did: &'a str,
        run_doc_id: &'a str,
        run: &'a CommandRun,
    ) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(gents_documents::record_manual_command_run(
            &self.node, node_did, run_doc_id, run,
        ))
    }

    fn stop_for_budget<'a>(
        &'a self,
        node_did: &'a str,
        trigger_id: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(gents_documents::stop_trigger_for_budget(
            &self.node, node_did, trigger_id, reason,
        ))
    }

    fn check_task_launch_allowed<'a>(
        &'a self,
        node_did: &'a str,
        task_id: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<bool>> {
        let node = Arc::clone(&self.node);
        let node_did = node_did.to_owned();
        let task_id = task_id.to_owned();
        Box::pin(async move {
            let runtime = identity::Did::new(node_did.as_str())?;
            let runtime_access = gents_store::config_client::ConfigAccess::local_as(
                Arc::clone(&node),
                runtime.clone(),
            );
            let query = format!(
                r#"{{ Task(filter: {{ node_did: {{ _eq: "{}" }}, task_id: {{ _eq: "{}" }} }}) {{ _docID tenant_id }} }}"#,
                gents_store::graphql::escape_graphql_string(&node_did),
                gents_store::graphql::escape_graphql_string(&task_id),
            );
            let response = runtime_access.execute(&query).await?;
            let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Task");
            let mut node_task_doc = None;
            for row in rows {
                let tid = row
                    .get("tenant_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                if tid.is_empty() {
                    node_task_doc = row
                        .get("_docID")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                    break;
                }
            }
            let Some(task_doc_id) = node_task_doc else {
                return Ok(false);
            };
            let owner = gents_store::config_client::ConfigAccess::transact_local_readonly(
                &node,
                Some(runtime),
                "command_task.owner_check",
                |txn| {
                    let doc_id = task_doc_id.clone();
                    Box::pin(async move {
                        let owners = txn
                            .document_owners("Task", std::slice::from_ref(&doc_id))
                            .await?;
                        Ok::<_, gents_store::config_client::ConfigClientError>(
                            owners
                                .into_iter()
                                .find(|observed| observed.doc_id == doc_id && observed.visible)
                                .and_then(|observed| observed.owner),
                        )
                    })
                },
            )
            .await?;
            let Some(owner_did) = owner else {
                return Ok(false);
            };
            Ok(
                gents_store::identity::actor_holds_node_update(
                    &node,
                    &node_did,
                    owner_did.as_str(),
                )
                .await?,
            )
        })
    }
}

struct RunningCommand {
    run_id: String,
    cancellation: TaskHookCancellation,
    done: watch::Receiver<bool>,
}

/// The runtime's own record of the commands its fires launched: a process
/// lives only as long as the runtime, so this is the in-flight marker.
#[derive(Default)]
pub(crate) struct CommandRuns {
    running: RapidHashMap<String, Vec<RunningCommand>>,
    admitted: RapidHashMap<String, VecDeque<AdmittedFire>>,
}

/// A fire admitted within the last hour: it counts against the Trigger's
/// budget, and a source re-emitting its fire before its cursor advanced is a
/// duplicate of it rather than a second run.
struct AdmittedFire {
    at: DateTime<Utc>,
    fire_key: String,
    run_id: String,
}

/// Where a run records itself: its Trigger, its manual `CommandTaskRun`
/// document, or nowhere.
#[derive(Clone)]
enum RunRecordTarget {
    Trigger(String),
    Manual { run_doc_id: String },
    None,
}

#[derive(Clone)]
struct RunRecord {
    host: Arc<dyn CommandHost>,
    node_did: String,
    target: RunRecordTarget,
}

impl RunRecord {
    async fn write(&self, run: &CommandRun) {
        match &self.target {
            RunRecordTarget::Trigger(trigger_id) => {
                if let Err(error) = self.host.record_run(&self.node_did, trigger_id, run).await {
                    tracing::warn!(%trigger_id, run_id = %run.run_id, %error, "failed to record command Task run");
                }
            }
            RunRecordTarget::Manual { run_doc_id } => {
                if let Err(error) = self
                    .host
                    .record_manual_run(&self.node_did, run_doc_id, run)
                    .await
                {
                    tracing::warn!(%run_doc_id, run_id = %run.run_id, %error, "failed to record manual command Task run");
                }
            }
            RunRecordTarget::None => {}
        }
    }
}

fn finished_state(result: &HookCommandResult) -> CommandRunState {
    match result {
        HookCommandResult::Exited { code: Some(0) } => CommandRunState::Succeeded,
        HookCommandResult::Exited { .. } | HookCommandResult::LaunchFailed => {
            CommandRunState::Failed
        }
        HookCommandResult::TimedOut => CommandRunState::TimedOut,
        HookCommandResult::Interrupted => CommandRunState::Interrupted,
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn reject(intent: FireIntent, result: FireResult) -> FireResult {
    (intent.on_result)(result.clone());
    result
}

impl TriggerEngine {
    pub(super) async fn dispatch_command(
        &self,
        intent: FireIntent,
        command: TaskCommand,
    ) -> FireResult {
        let snapshot = self.snapshot_rx.borrow().clone();
        let schedule = match intent.trigger_id.as_deref() {
            Some(trigger_id) if intent.trigger_kind != TriggerKind::Event => {
                match snapshot.active_schedules().get(trigger_id) {
                    Some(schedule) => Some(schedule.clone()),
                    None => {
                        return reject(
                            intent,
                            FireResult::Skipped {
                                reason: "trigger disabled".into(),
                            },
                        )
                    }
                }
            }
            _ => None,
        };
        if let Err(error) = validate_command_delivery(
            intent.trigger_kind,
            schedule
                .as_ref()
                .is_some_and(|schedule| schedule.session_id_template.is_some()),
        ) {
            return reject(
                intent,
                FireResult::Rejected {
                    error: error.to_string(),
                },
            );
        }
        let Some(host) = self
            .command_host
            .clone()
            .filter(|host| host.allows_bash_write())
        else {
            return reject(
                intent,
                FireResult::Rejected {
                    error: "command Tasks require host.bash write access".into(),
                },
            );
        };
        let node_did = snapshot.local_did.clone();
        match host
            .check_task_launch_allowed(&node_did, &intent.task.task_id)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                return reject(
                    intent,
                    FireResult::Rejected {
                        error: "tenant-authored command Task refused by TenantToolsCeiling".into(),
                    },
                );
            }
            Err(error) => {
                return reject(
                    intent,
                    FireResult::Errored {
                        error: format!("failed to verify command Task authority: {error}"),
                    },
                );
            }
        }
        let key = intent
            .trigger_id
            .clone()
            .unwrap_or_else(|| format!("manual:{}", intent.task.task_id));
        let run_id = intent
            .manual_command_run
            .as_ref()
            .map(|target| target.run_id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let cancellation = TaskHookCancellation::under(&self.command_shutdown);
        let (done_tx, done_rx) = watch::channel(false);
        let superseded = {
            let mut runs = self.command_runs.lock().await;
            let now = Utc::now();
            runs.admitted.retain(|_, window| {
                while window
                    .front()
                    .is_some_and(|fire| fire.at <= now - chrono::Duration::hours(1))
                {
                    window.pop_front();
                }
                !window.is_empty()
            });
            let window = runs.admitted.entry(key.clone()).or_default();
            if let Some(prior) = window
                .iter()
                .find(|fire| fire.fire_key == intent.durable_fire_key)
            {
                let request_id = prior.run_id.clone();
                drop(runs);
                return reject(intent, FireResult::Duplicate { request_id });
            }
            let admitted = window.len();
            let admission = admit_command(
                intent.concurrency,
                runs.running
                    .get(&key)
                    .is_some_and(|running| !running.is_empty()),
            );
            match admission {
                CommandAdmission::RefuseQueued => {
                    drop(runs);
                    return reject(
                        intent,
                        FireResult::Rejected {
                            error: "queued_serial queues fires for an Agent; a command Task's Trigger takes parallel, serial or latest_only".into(),
                        },
                    );
                }
                CommandAdmission::SkipBusy => {
                    drop(runs);
                    return reject(
                        intent,
                        FireResult::Skipped {
                            reason: SERIAL_BUSY.to_string(),
                        },
                    );
                }
                CommandAdmission::SupersedeThenStart | CommandAdmission::Start => {}
            }
            if let Some(schedule) = &schedule {
                if gents_observe::triggers::engine::durable::fire_budget_exhausted(
                    schedule.max_fires_per_hour,
                    admitted,
                ) {
                    drop(runs);
                    let (_, logical_trigger_id) =
                        gents_protocol::trigger_delivery::split_scoped_automation_key(&key);
                    let reason = gents_observe::triggers::engine::durable::budget_stop_reason(
                        logical_trigger_id,
                        schedule.max_fires_per_hour,
                    );
                    if let Err(error) = host.stop_for_budget(&node_did, &key, &reason).await {
                        return reject(
                            intent,
                            FireResult::Errored {
                                error: format!("stop Trigger for its fire budget: {error}"),
                            },
                        );
                    }
                    return reject(intent, FireResult::BudgetExhausted { reason });
                }
            }
            runs.admitted
                .entry(key.clone())
                .or_default()
                .push_back(AdmittedFire {
                    at: now,
                    fire_key: intent.durable_fire_key.clone(),
                    run_id: run_id.clone(),
                });
            let running = runs.running.entry(key.clone()).or_default();
            // Interrupted only once this fire is admitted, so a refused fire
            // leaves the run it would have superseded going.
            let superseded = if admission == CommandAdmission::SupersedeThenStart {
                running
                    .iter()
                    .map(|run| {
                        run.cancellation.interrupt();
                        run.done.clone()
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            running.push(RunningCommand {
                run_id: run_id.clone(),
                cancellation: cancellation.clone(),
                done: done_rx,
            });
            superseded
        };
        tracing::info!(
            task_id = %intent.task.task_id,
            trigger_id = ?intent.trigger_id,
            %run_id,
            "starting command Task run for trigger fire"
        );
        let target = match (&intent.trigger_id, &intent.manual_command_run) {
            (Some(trigger_id), _) => RunRecordTarget::Trigger(trigger_id.clone()),
            (None, Some(manual)) => RunRecordTarget::Manual {
                run_doc_id: manual.run_doc_id.clone(),
            },
            (None, None) => RunRecordTarget::None,
        };
        let record = RunRecord {
            host,
            node_did,
            target,
        };
        let runs = self.command_runs.clone();
        let task_id = intent.task.task_id.clone();
        let started = run_id.clone();
        nuclei::spawn(async move {
            for mut prior in superseded {
                let _ = prior.wait_for(|done| *done).await;
            }
            run_command(record, &task_id, command, &run_id, cancellation).await;
            let mut runs = runs.lock().await;
            if let Some(running) = runs.running.get_mut(&key) {
                running.retain(|run| run.run_id != run_id);
                if running.is_empty() {
                    runs.running.remove(&key);
                }
            }
            drop(runs);
            let _ = done_tx.send(true);
        })
        .detach();
        reject(intent, FireResult::CommandStarted { run_id: started })
    }
}

async fn run_command(
    record: RunRecord,
    task_id: &str,
    command: TaskCommand,
    run_id: &str,
    cancellation: TaskHookCancellation,
) {
    let started_at = now();
    let mut run = CommandRun {
        run_id: run_id.to_owned(),
        state: CommandRunState::Running,
        exit_code: None,
        output_tail: None,
        started_at,
        finished_at: None,
    };
    record.write(&run).await;
    let hook = TaskHook {
        hook_id: "command".into(),
        phase: TaskHookPhase::Before,
        command: command.argv,
        timeout_secs: command.timeout_secs,
        skip_exit_codes: Vec::new(),
    };
    match record.host.command_root().await {
        Ok(cwd) => {
            let attempt =
                ManagedTaskHookExec::new(cwd, cancellation, record.host.allows_bash_write())
                    .attempt(&hook)
                    .await;
            run.state = finished_state(&attempt.result);
            run.exit_code = match attempt.result {
                HookCommandResult::Exited { code } => code,
                _ => None,
            };
            let tail = attempt.output_tail();
            run.output_tail = (!tail.is_empty()).then_some(tail);
        }
        Err(error) => {
            run.state = CommandRunState::Failed;
            run.output_tail = Some(format!("{error:#}"));
        }
    }
    run.finished_at = Some(now());
    tracing::info!(%task_id, %run_id, state = ?run.state, exit_code = ?run.exit_code, "command Task run finished");
    record.write(&run).await;
}
