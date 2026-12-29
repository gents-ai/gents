use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::Utc;
use defra_node::Node as EmbeddedNode;
use nuclei::sync::CancellationToken;
use serde::{Deserialize, Serialize};

use gents_documents::config_projection;
use gents_documents::{Task, TaskHook, TaskHookPhase};
use gents_protocol::row::AgentRequest;
use gents_session::exec::{run_managed_exec, ManagedExecOutcome, ManagedExecRequest};
use gents_session::request::lifecycle::RequestTerminalOutcome;
use gents_store::collection::Collection;
use gents_store::graphql::escape_graphql_string;

#[cfg(test)]
#[path = "task_hooks/generated_policy_tests.rs"]
mod generated_policy_tests;
#[path = "task_hooks/records.rs"]
mod records;
#[cfg(test)]
#[path = "task_hooks/tests.rs"]
mod tests;

#[cfg(any(test, feature = "test-fixtures"))]
pub use records::RecordedHookAttempt;
pub use records::TaskHookRecordHandle;
pub use records::{recover_task_hook_records, TaskHookRecord, TaskHookRecordStore};

pub(crate) const DEFAULT_TASK_HOOK_TIMEOUT_SECS: u64 = 120;

/// Bounds each captured hook process stream before building the attempt detail.
const HOOK_OUTPUT_BYTE_CAP: usize = 64 * 1024;

/// The command a task hook runs. A hook runs outside every tool call, so it
/// carries only its own deadline, cancellation and recorder (Lean
/// `CallEnvelope.task_hook_sees_no_request_context`).
pub fn hook_exec_request(
    hook: &TaskHook,
    cwd: PathBuf,
    deadline_at: chrono::DateTime<Utc>,
    cancellation: CancellationToken,
    recorder: Option<gents_session::exec::ownership::ProcessRecorder>,
) -> ManagedExecRequest {
    ManagedExecRequest {
        argv: hook.command.clone(),
        cwd,
        deadline_at: Some(deadline_at),
        cancellation_token: cancellation,
        max_output_bytes: HOOK_OUTPUT_BYTE_CAP,
        stdin: Vec::new(),
        environment: None,
        tool_name: Some(format!("task_hook:{}", hook.hook_id)),
        live_output: None,
        process_recorder: recorder,
        linux_sandbox: None,
    }
}

/// A failure reason carries only a tail of hook output so request failure
/// summaries do not grow with the full captured output.
const FAILURE_REASON_OUTPUT_CAP: usize = 4 * 1024;

pub fn effective_timeout_secs(hook: &TaskHook) -> u64 {
    match hook.timeout_secs {
        None => DEFAULT_TASK_HOOK_TIMEOUT_SECS,
        Some(configured) => configured.max(0) as u64,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HookCommandResult {
    Exited { code: Option<i64> },
    LaunchFailed,
    TimedOut,
    Interrupted,
}

impl HookCommandResult {
    pub fn succeeded(&self) -> bool {
        matches!(self, Self::Exited { code: Some(0) })
    }

    fn describe(&self) -> String {
        match self {
            Self::Exited { code: Some(code) } => format!("exited with status {code}"),
            Self::Exited { code: None } => "was terminated by a signal".to_string(),
            Self::LaunchFailed => "failed to launch".to_string(),
            Self::TimedOut => "exceeded its timeout".to_string(),
            Self::Interrupted => "was interrupted".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookAttempt {
    pub hook_id: String,
    pub result: HookCommandResult,
    pub(crate) detail: String,
}

impl HookAttempt {
    /// The end of the captured output, bounded like a failure reason.
    pub fn output_tail(&self) -> String {
        failure_reason_tail(&self.detail)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookPrimaryError {
    Hook(String),
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TaskHookOutcome {
    #[default]
    Success,
    Failure(HookPrimaryError),
    Interrupted,
    Parked,
}

impl TaskHookOutcome {
    pub fn terminal_outcome(&self) -> Option<RequestTerminalOutcome> {
        match self {
            Self::Success => Some(RequestTerminalOutcome::Completed),
            Self::Failure(_) => Some(RequestTerminalOutcome::Failed),
            Self::Interrupted => Some(RequestTerminalOutcome::Interrupted),
            Self::Parked => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAgentResult {
    Success,
    Failure,
    Cancelled,
    Interrupted,
    Parked,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskHookRun {
    pub outcome: TaskHookOutcome,
    pub before_attempted: Vec<HookAttempt>,
    pub after_success_attempted: Vec<HookAttempt>,
    pub after_failure_attempted: Vec<HookAttempt>,
    pub finally_attempted: Vec<HookAttempt>,
    pub agent_result: Option<TaskAgentResult>,
}

impl TaskHookRun {
    pub fn cleanup_errors(&self) -> Vec<String> {
        self.finally_attempted
            .iter()
            .filter(|attempt| !attempt.result.succeeded())
            .map(|attempt| attempt.hook_id.clone())
            .collect()
    }

    pub fn final_outcome(&self) -> TaskHookOutcome {
        match &self.outcome {
            TaskHookOutcome::Success => phase_outcome(&self.finally_attempted),
            other => other.clone(),
        }
    }

    pub fn hook_failure_reason(&self, hook_id: &str) -> String {
        let attempt = self
            .before_attempted
            .iter()
            .chain(&self.after_success_attempted)
            .chain(&self.after_failure_attempted)
            .chain(&self.finally_attempted)
            .find(|attempt| attempt.hook_id == hook_id && !attempt.result.succeeded());
        match attempt {
            None => format!("task hook {hook_id} failed"),
            Some(attempt) => {
                let mut reason = format!("task hook {hook_id} {}", attempt.result.describe());
                if !attempt.detail.is_empty() {
                    reason.push('\n');
                    reason.push_str(&failure_reason_tail(&attempt.detail));
                }
                reason
            }
        }
    }
}

fn failure_reason_tail(detail: &str) -> String {
    let tail = gents_session::request::streaming::tail_window(detail, FAILURE_REASON_OUTPUT_CAP);
    if tail.len() == detail.len() {
        tail.to_owned()
    } else {
        format!("…{tail}")
    }
}

#[async_trait::async_trait]
pub trait TaskHookExec: Send + Sync {
    async fn attempt(&self, hook: &TaskHook) -> HookAttempt;
}

fn hooks_of_phase(hooks: &[TaskHook], phase: TaskHookPhase) -> impl Iterator<Item = &TaskHook> {
    hooks.iter().filter(move |hook| hook.phase == phase)
}

async fn run_phase(
    hooks: &[TaskHook],
    phase: TaskHookPhase,
    exec: &dyn TaskHookExec,
) -> Vec<HookAttempt> {
    let mut attempts = Vec::new();
    for hook in hooks_of_phase(hooks, phase) {
        let attempt = exec.attempt(hook).await;
        let succeeded = attempt.result.succeeded();
        attempts.push(attempt);
        if !succeeded {
            break;
        }
    }
    attempts
}

async fn run_finally(hooks: &[TaskHook], exec: &dyn TaskHookExec) -> Vec<HookAttempt> {
    let mut attempts = Vec::new();
    for hook in hooks_of_phase(hooks, TaskHookPhase::Finally) {
        attempts.push(exec.attempt(hook).await);
    }
    attempts
}

fn phase_outcome(attempts: &[HookAttempt]) -> TaskHookOutcome {
    match attempts.iter().find(|attempt| !attempt.result.succeeded()) {
        None => TaskHookOutcome::Success,
        Some(attempt) => match attempt.result {
            HookCommandResult::Interrupted => TaskHookOutcome::Interrupted,
            _ => TaskHookOutcome::Failure(HookPrimaryError::Hook(attempt.hook_id.clone())),
        },
    }
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn run_task_hooks<Work, Fut>(
    hooks: &[TaskHook],
    exec: &dyn TaskHookExec,
    work: Work,
) -> TaskHookRun
where
    Work: FnOnce() -> Fut,
    Fut: std::future::Future<Output = TaskAgentResult>,
{
    run_task_hooks_with_before(hooks, exec, None, work).await
}

pub async fn run_task_hooks_with_before<Work, Fut>(
    hooks: &[TaskHook],
    exec: &dyn TaskHookExec,
    recorded_before: Option<Vec<HookAttempt>>,
    work: Work,
) -> TaskHookRun
where
    Work: FnOnce() -> Fut,
    Fut: std::future::Future<Output = TaskAgentResult>,
{
    let mut run = TaskHookRun {
        before_attempted: match recorded_before {
            Some(attempts) => attempts,
            None => run_phase(hooks, TaskHookPhase::Before, exec).await,
        },
        ..Default::default()
    };
    let skipped = run
        .before_attempted
        .iter()
        .find(|attempt| !attempt.result.succeeded())
        .is_some_and(|attempt| {
            matches!(attempt.result, HookCommandResult::Exited { code: Some(code) }
                if code != 0 && hooks.iter().find(|hook| hook.hook_id == attempt.hook_id)
                    .is_some_and(|hook| hook.skip_exit_codes.contains(&code)))
        });
    if !skipped {
        match phase_outcome(&run.before_attempted) {
            TaskHookOutcome::Interrupted => run.outcome = TaskHookOutcome::Interrupted,
            TaskHookOutcome::Parked => unreachable!("hook phase cannot park"),
            TaskHookOutcome::Failure(error) => {
                run.outcome = TaskHookOutcome::Failure(error);
                run.after_failure_attempted =
                    run_phase(hooks, TaskHookPhase::AfterFailure, exec).await;
            }
            TaskHookOutcome::Success => {
                let agent = work().await;
                run.agent_result = Some(agent);
                match agent {
                    TaskAgentResult::Parked => {
                        run.outcome = TaskHookOutcome::Parked;
                        return run;
                    }
                    TaskAgentResult::Cancelled | TaskAgentResult::Interrupted => {
                        run.outcome = TaskHookOutcome::Interrupted
                    }
                    TaskAgentResult::Success => {
                        let after = run_phase(hooks, TaskHookPhase::AfterSuccess, exec).await;
                        run.outcome = phase_outcome(&after);
                        run.after_success_attempted = after;
                    }
                    TaskAgentResult::Failure => {
                        run.outcome = TaskHookOutcome::Failure(HookPrimaryError::Agent);
                        run.after_failure_attempted =
                            run_phase(hooks, TaskHookPhase::AfterFailure, exec).await;
                    }
                }
            }
        }
    }
    run.finally_attempted = run_finally(hooks, exec).await;
    run
}

#[derive(Clone)]
pub struct TaskHookCancellation {
    shutdown: CancellationToken,
    interrupt: CancellationToken,
}

impl Default for TaskHookCancellation {
    fn default() -> Self {
        Self::under(&CancellationToken::new())
    }
}

impl TaskHookCancellation {
    pub fn under(shutdown: &CancellationToken) -> Self {
        let shutdown = shutdown.child_token();
        let interrupt = shutdown.child_token();
        Self {
            shutdown,
            interrupt,
        }
    }

    pub fn interrupt(&self) {
        self.interrupt.cancel();
    }

    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    fn for_phase(&self, phase: TaskHookPhase) -> &CancellationToken {
        match phase {
            TaskHookPhase::Finally => &self.shutdown,
            TaskHookPhase::Before | TaskHookPhase::AfterSuccess | TaskHookPhase::AfterFailure => {
                &self.interrupt
            }
        }
    }

    pub fn follow(
        &self,
        mut interrupt: nuclei::sync::watch::Receiver<
            Option<gents_session::request::interrupt::InterruptIntent>,
        >,
        mut shutdown: nuclei::sync::watch::Receiver<bool>,
        ownership_lost: CancellationToken,
    ) -> nuclei::Task<()> {
        if *shutdown.borrow() {
            self.shutdown();
        } else if interrupt.borrow().is_some() || ownership_lost.is_cancelled() {
            self.interrupt();
        }
        let cancellation = self.clone();
        nuclei::spawn(async move {
            let ordinary = async {
                nuclei::select! {
                    Ok(_) = interrupt.wait_for(Option::is_some) => {}
                    () = ownership_lost.cancelled() => {}
                }
                cancellation.interrupt();
            };
            let all = async {
                if shutdown.wait_for(|stopping| *stopping).await.is_ok() {
                    cancellation.shutdown();
                }
            };
            nuclei::join!(ordinary, all);
        })
    }
}

/// Hooks run in the admitted host root and remain inside the request deadline fixed at claim.
pub struct ManagedTaskHookExec {
    cwd: PathBuf,
    cancellation: TaskHookCancellation,
    host_bash_write: bool,
    record: Option<TaskHookRecordHandle>,
    execution: Option<(
        std::sync::Arc<EmbeddedNode>,
        String,
        gents_session::request::lifecycle::RequestExecutionLease,
    )>,
}

impl ManagedTaskHookExec {
    pub fn new(cwd: PathBuf, cancellation: TaskHookCancellation, host_bash_write: bool) -> Self {
        Self {
            cwd,
            cancellation,
            host_bash_write,
            record: None,
            execution: None,
        }
    }

    pub fn with_execution_lease(
        mut self,
        node: std::sync::Arc<EmbeddedNode>,
        request_doc_id: String,
        lease: gents_session::request::lifecycle::RequestExecutionLease,
    ) -> Self {
        self.execution = Some((node, request_doc_id, lease));
        self
    }

    pub fn with_record(mut self, record: Option<TaskHookRecordHandle>) -> Self {
        self.record = record;
        self
    }
}

fn detail(stdout: &[u8], stderr: &[u8]) -> String {
    let mut detail = String::new();
    for stream in [stdout, stderr] {
        let text = String::from_utf8_lossy(stream);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if !detail.is_empty() {
            detail.push('\n');
        }
        detail.push_str(text);
    }
    detail
}

#[async_trait::async_trait]
impl TaskHookExec for ManagedTaskHookExec {
    /// Persist the attempt before launch so recovery cannot repeat an unrecorded host effect.
    async fn attempt(&self, hook: &TaskHook) -> HookAttempt {
        let refused = |result, detail: String| HookAttempt {
            hook_id: hook.hook_id.clone(),
            result,
            detail,
        };
        let deadline_at =
            Utc::now() + chrono::Duration::seconds(effective_timeout_secs(hook) as i64);
        let cancellation = self.cancellation.for_phase(hook.phase);
        if cancellation.is_cancelled() {
            return refused(
                HookCommandResult::Interrupted,
                "cancelled before launch".to_string(),
            );
        }
        if let Some(record) = &self.record {
            if let Err(error) = record.attempt_started(&hook.hook_id).await {
                return refused(
                    HookCommandResult::LaunchFailed,
                    format!("could not record the attempt before launch: {error}"),
                );
            }
        }
        let refusal = if hook.phase != TaskHookPhase::Finally {
            match &self.execution {
                Some((node, request_doc_id, lease)) => match lease
                    .owns_execution(node, request_doc_id)
                    .await
                {
                    Ok(true) => None,
                    Ok(false) => {
                        self.cancellation.interrupt();
                        Some(refused(
                            HookCommandResult::Interrupted,
                            "execution ownership lost before launch".to_owned(),
                        ))
                    }
                    Err(error) => Some(refused(
                        HookCommandResult::LaunchFailed,
                        format!("could not verify execution ownership before launch: {error:#}"),
                    )),
                },
                None => None,
            }
        } else {
            None
        };
        let refusal = refusal
            .or_else(|| {
                cancellation.is_cancelled().then(|| {
                    refused(
                        HookCommandResult::Interrupted,
                        "cancelled before launch".to_owned(),
                    )
                })
            })
            .or_else(|| {
                (!self.host_bash_write).then(|| {
                    refused(
                        HookCommandResult::LaunchFailed,
                        "task hooks require host.bash write access".to_owned(),
                    )
                })
            })
            .or_else(|| {
                (!self.cwd.is_absolute()).then(|| {
                    refused(
                        HookCommandResult::LaunchFailed,
                        "task hooks require an admitted absolute host root".to_owned(),
                    )
                })
            });
        if let Some(attempt) = refusal {
            if let Some(record) = &self.record {
                record
                    .attempt_finished(&hook.hook_id, &attempt.result)
                    .await;
            }
            return attempt;
        }
        let recorder = self
            .record
            .as_ref()
            .map(|record| record.process_recorder(&hook.hook_id));
        let outcome = run_managed_exec(hook_exec_request(
            hook,
            self.cwd.clone(),
            deadline_at,
            cancellation.clone(),
            recorder,
        ))
        .await;
        let (result, detail) = match outcome {
            ManagedExecOutcome::Exited {
                code,
                stdout,
                stderr,
                ..
            } => (
                HookCommandResult::Exited {
                    code: code.map(i64::from),
                },
                detail(&stdout, &stderr),
            ),
            ManagedExecOutcome::TimedOut { stdout, stderr, .. } => {
                (HookCommandResult::TimedOut, detail(&stdout, &stderr))
            }
            ManagedExecOutcome::Cancelled { stdout, stderr, .. } => {
                (HookCommandResult::Interrupted, detail(&stdout, &stderr))
            }
            ManagedExecOutcome::SpawnFailed { error } => (HookCommandResult::LaunchFailed, error),
        };
        if let Some(record) = &self.record {
            record.attempt_finished(&hook.hook_id, &result).await;
        }
        HookAttempt {
            hook_id: hook.hook_id.clone(),
            result,
            detail,
        }
    }
}

pub async fn resolve_request_task_hooks(
    access: &gents_store::config_client::ConfigAccess,
    request: &AgentRequest,
) -> Result<(Vec<TaskHook>, bool)> {
    let task_id = match load_fire_task_id(access, request).await? {
        Some(task_id) => Some(task_id),
        None if request.has_automated_trigger_lineage() => {
            let trigger_id = request
                .caused_by_trigger_id
                .as_deref()
                .context("automated trigger lineage has no trigger_id")?;
            load_trigger_task_id(access, &request.node_did, trigger_id).await?
        }
        None => None,
    };
    let Some(task_id) = task_id else {
        return Ok((Vec::new(), false));
    };
    let task = bound_task(
        &task_id,
        load_task(access, &request.node_did, &task_id).await?,
    )?;
    task.validate()
        .with_context(|| format!("Task {task_id} hooks are not admissible"))?;
    Ok((task.hooks, true))
}

/// Why a request fired from a Task is refused before any hook or agent step:
/// it never runs without the hooks of the Task it was fired from.
#[derive(Debug, thiserror::Error)]
pub enum TaskBindingRefusal {
    #[error("Task {task_id} this request was fired from no longer exists; refusing to run it without its hooks")]
    Missing { task_id: String },
    #[error("Task {task_id} this request was fired from is disabled; refusing to run it")]
    Disabled { task_id: String },
}

pub fn bound_task(task_id: &str, task: Option<Task>) -> Result<Task, TaskBindingRefusal> {
    let task = task.ok_or_else(|| TaskBindingRefusal::Missing {
        task_id: task_id.to_owned(),
    })?;
    if !task.enabled {
        return Err(TaskBindingRefusal::Disabled {
            task_id: task_id.to_owned(),
        });
    }
    Ok(task)
}

fn nonempty_task_id(task_id: Option<String>) -> Option<String> {
    task_id
        .map(|task_id| task_id.trim().to_owned())
        .filter(|task_id| !task_id.is_empty())
}

#[derive(Deserialize)]
struct TaskIdRow {
    task_id: Option<String>,
}

async fn load_fire_task_id(
    access: &gents_store::config_client::ConfigAccess,
    request: &AgentRequest,
) -> Result<Option<String>> {
    use gents_protocol::document_query::{
        fields::trigger_fire as fields, filed_under_session, Filter, Query, Selection,
    };
    let request_id = &request.request_id;
    let query = Query::select(Selection::new().field(fields::TASK_ID))
        .filter(Filter::eq(fields::OWNER_DID, &request.node_did))
        .filter(filed_under_session(&request.node_did, &request.session_id))
        .filter(Filter::eq(fields::REQUEST_ID, request_id))
        .limit(2)
        .render();
    let response = access.read(&query).await?;
    let rows: Vec<TaskIdRow> = serde_json::from_value(response["data"]["TriggerFire"].clone())?;
    anyhow::ensure!(
        rows.len() <= 1,
        "request {request_id:?} has multiple Task fire receipts"
    );
    Ok(nonempty_task_id(
        rows.into_iter().next().and_then(|row| row.task_id),
    ))
}

async fn load_trigger_task_id(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    trigger_id: &str,
) -> Result<Option<String>> {
    use gents_protocol::document_query::{fields::trigger as fields, Filter, Query, Selection};
    let query = Query::select(
        Selection::doc_id()
            .field(fields::TENANT_ID)
            .field(fields::TASK_ID),
    )
    .filter(Filter::eq(fields::NODE_DID, node_did))
    .filter(Filter::eq(fields::TRIGGER_ID, trigger_id))
    .render();
    let response = access
        .run_configuration(node_did, &query, &["Trigger"])
        .await?;
    let rows: Vec<TaskIdRow> = serde_json::from_value(response["data"]["Trigger"].clone())?;
    anyhow::ensure!(
        rows.len() <= 1,
        "ambiguous Trigger {trigger_id:?} for {node_did:?}"
    );
    Ok(nonempty_task_id(
        rows.into_iter().next().and_then(|row| row.task_id),
    ))
}

async fn load_task(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    task_id: &str,
) -> Result<Option<Task>> {
    let (fields, _) = config_projection(Collection::Task, None)?;
    let response = access.execute_configuration(
        node_did,
        &format!(
            "{{ Task(filter: {{ node_did: {{_eq: \"{}\"}}, task_id: {{_eq: \"{}\"}} }}) {{ _docID tenant_id {} }} }}",
            escape_graphql_string(node_did),
            escape_graphql_string(task_id),
            fields.join(" "),
        ),
        &["Task"],
    )
    .await?;
    let rows: Vec<serde_json::Value> = serde_json::from_value(response["data"]["Task"].clone())?;
    anyhow::ensure!(
        rows.len() <= 1,
        "ambiguous Task {task_id:?} for {node_did:?}"
    );
    let Some(mut row) = rows.into_iter().next() else {
        return Ok(None);
    };
    if let Some(row) = row.as_object_mut() {
        row.remove("_docID");
        row.remove("tenant_id");
    }
    let (_, canonical) = config_projection(Collection::Task, Some(&row))?;
    let canonical = canonical.context("Task row has no canonical configuration")?;
    serde_json::from_value(canonical)
        .with_context(|| format!("decoding Task {task_id:?}"))
        .map(Some)
}
