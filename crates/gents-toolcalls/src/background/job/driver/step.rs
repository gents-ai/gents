use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use gents_protocol::job::{
    JobPin, JobState, JobStepInput, JobStepOutput, JOB_GUEST_STATE_MAX_BYTES,
};
use gents_protocol::plugin::PluginExecutionReceipt;

use super::super::admit::{admit_step, fresh_spawns, terminal_count, PolicyDenialDetail, Refusal};
use super::super::control::{kill, KillCause};
use super::super::effects::{
    interrupt_slots, recover_step_commit, stage_recorded_effects_in_txn, write_scratch, JobContext,
};
use super::super::input::{build_step_input, StepKind, StepSnapshot};
use super::super::records::{
    read_pin, read_progress, write_progress_in_txn, write_step_state_in_txn, HostProgressFacts,
    RecordError,
};
use super::context::step_context;
use super::output::{guest_state_of, progress_of, scratch_of, settlement_of, writes_of};
use super::rows::{load_lifecycle, read_lifecycle_state, read_step_row, read_step_row_in_txn};
use super::settle::settle_plugin_job_in_txn;
use super::{step_failure, JobRuntime, StepFailure};
use crate::background::job::job_calls::JobCaller;
use crate::call::lifecycle::{PluginJobTerminal, ToolCallLifecycle};
use gents_documents::plugin_coordinate::parse_coordinate;
use gents_pack::plugin::store::{InstalledPlugin, PublishedPluginReadError};
use gents_pack::plugin::GuestTrap;
use gents_plugin_exec::data::{DataCaller, StampContext};
use gents_protocol::job::keys::job_session_id;
use gents_protocol::request_lifecycle::SessionMessageCause;
use gents_protocol::session::SessionScope;
use gents_protocol::tool_call::ToolCallState;
use gents_session::tool_control::background_status::ProcessControlScope;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};

/// What one `run_step` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    /// The step committed and the row keeps running.
    Committed,
    /// The step committed a terminal output and the row settled.
    Settled,
    /// The input was stale; nothing committed and the row is re-stepped.
    Stale,
    /// Admission refused; the row failed closed through `control::kill`.
    Refused(Refusal),
}

/// What the step transaction decided.
enum Stepped {
    /// The row had already ended; the step did nothing.
    Ended,
    Stale,
    Refused(Refusal, Option<PolicyDenialDetail>),
    Stopped,
    Committed(Option<PluginJobTerminal>),
}

/// Why a step returned no outcome.
#[derive(Debug, thiserror::Error)]
pub(super) enum StepError {
    /// The invocation failed in a way that counts towards
    /// `plugin_job_step_failed`.
    #[error("{context}")]
    Failed {
        #[source]
        failure: StepFailure,
        context: String,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
}

impl StepError {
    /// The erased error of `run_step`: a counted failure stays the root under
    /// its context, where `anyhow::Error::downcast_ref` finds it.
    pub(super) fn erase(self) -> anyhow::Error {
        match self {
            Self::Failed { failure, context } => anyhow::Error::new(failure).context(context),
            Self::Other(error) => error,
        }
    }
}

/// Runs one step of the running job row `row_doc_id`: builds its input, runs
/// the plugin on the shared executor without a tool dispatcher, and commits
/// the step in one revision-checked transaction.
pub async fn run_step(
    runtime: &JobRuntime,
    row_doc_id: &str,
    actor: &identity::Did,
) -> Result<StepOutcome> {
    try_step(runtime, row_doc_id, actor)
        .await
        .map_err(StepError::erase)
}

/// `run_step`, keeping a counted failure typed for the driver.
pub(super) async fn try_step(
    runtime: &JobRuntime,
    row_doc_id: &str,
    actor: &identity::Did,
) -> std::result::Result<StepOutcome, StepError> {
    let access = runtime.agent_access(actor)?;
    let mut lifecycle = load_lifecycle(&access, row_doc_id).await?;
    let row_running = lifecycle.is_running();
    // The precheck avoids invoking a guest for an already-stopped session;
    // `step_transaction` repeats this exact-scope read at the write boundary.
    let session_stopped = row_running
        && gents_session::session::session_is_stopped(
            &runtime.node,
            lifecycle.actor(),
            lifecycle.node_did(),
            lifecycle.session_id(),
            lifecycle.requester_did(),
        )
        .await?;
    if !super::super::recovery::step_invocation_allowed(row_running, session_stopped) {
        if !row_running {
            return Ok(StepOutcome::Refused(Refusal::Terminal));
        }
        kill(&access, &mut lifecycle, KillCause::Stop).await?;
        return Ok(StepOutcome::Settled);
    }
    let pin = read_pin(&access, row_doc_id)
        .await?
        .with_context(|| format!("job row {row_doc_id} has no job_pin"))?;
    let (namespace, name) = parse_coordinate(&pin.plugin_ref)?;
    let installed = match runtime.plugins.read_published(namespace, name) {
        Ok((record, _guard)) if record.digest == pin.engine_digest => record,
        Ok(_) => return Ok(fail_closed(&access, &mut lifecycle, Refusal::EngineChanged).await?),
        Err(error) if error.is_busy() => return Err(anyhow::Error::from(error).into()),
        Err(_) => return Ok(fail_closed(&access, &mut lifecycle, Refusal::NotAvailable).await?),
    };
    let (input, snapshot) = build_step_input(&access, runtime, row_doc_id, StepKind::Later).await?;
    try_step_on(runtime, &mut lifecycle, &installed, input, snapshot).await
}

/// The step of `input`, built from `snapshot`, on `installed`.
#[cfg(test)]
pub(super) async fn step_on(
    runtime: &JobRuntime,
    lifecycle: &mut ToolCallLifecycle,
    installed: &InstalledPlugin,
    input: JobStepInput,
    snapshot: StepSnapshot,
) -> Result<StepOutcome> {
    try_step_on(runtime, lifecycle, installed, input, snapshot)
        .await
        .map_err(StepError::erase)
}

async fn try_step_on(
    runtime: &JobRuntime,
    lifecycle: &mut ToolCallLifecycle,
    installed: &InstalledPlugin,
    input: JobStepInput,
    snapshot: StepSnapshot,
) -> std::result::Result<StepOutcome, StepError> {
    let access = runtime.agent_access(lifecycle.actor())?;
    let row_doc_id = input.job.row_doc_id.as_str();
    let pin = input
        .pin
        .clone()
        .with_context(|| format!("job row {row_doc_id} has no job_pin"))?;
    let caller = &input.caller;
    let agent_identity = runtime.agent_identity(&caller.node_did, &caller.agent_did)?;
    let jobs = JobCaller::new(
        runtime.node.clone(),
        ProcessControlScope {
            request_id: caller.request_id.clone(),
            session_id: caller.session_id.clone(),
            node_did: caller.node_did.clone(),
            requester_did: lifecycle.requester_did().map(str::to_owned),
        },
        StampContext::JobStep {
            caller_did: caller.agent_did.clone(),
            session_id: caller.session_id.clone(),
            request_doc_id: caller.request_doc_id.clone(),
            tool_call_doc_id: row_doc_id.to_owned(),
            job_row_doc_id: row_doc_id.to_owned(),
            chain_root_doc_id: pin.chain_root_doc_id.clone(),
        },
    )
    .with_agent_access(access.clone())
    .with_children(input.job.chain.clone(), input.ceiling.result_bytes);
    let (call, receipt) = runtime
        .plugins
        .call_job_step_with_receipt(
            installed,
            serde_json::to_value(&input).map_err(anyhow::Error::from)?,
            Some(DataCaller::for_agent(
                runtime.node.clone(),
                &caller.node_did,
                agent_identity.did(),
            )?),
            jobs.into_host(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
    let call = match call {
        Ok(call) => call,
        Err(error) => {
            let busy = error.publication_busy();
            let error = error.into_anyhow();
            if busy {
                return Err(error.into());
            }
            let trapped = GuestTrap::in_chain(&error);
            // A non-trap call error counts too: it raises no progress
            // revision, so recovery would otherwise re-step the row every sweep.
            return Err(StepError::Failed {
                failure: if trapped {
                    StepFailure::Trap(format!("{error:#}"))
                } else {
                    StepFailure::NotRun(format!("{error:#}"))
                },
                context: format!("the step of job row {row_doc_id} did not run"),
            });
        }
    };
    if let Some(failure) = step_failure(call.outcome.verdict, &call.outcome.diagnostics) {
        return Err(StepError::Failed {
            failure,
            context: format!(
                "the step of job row {row_doc_id} returned {:?}",
                call.outcome.verdict
            ),
        });
    }
    let output: JobStepOutput =
        serde_json::from_value(call.outcome.output).map_err(|error| StepError::Failed {
            failure: StepFailure::MalformedOutput(error.to_string()),
            context: format!("decoding the step output of job row {row_doc_id}"),
        })?;
    // Checked before the step transaction so the driver counts it.
    if let Some(bytes) = guest_state_of(&output)
        .map(|state| state.to_string().len())
        .filter(|bytes| *bytes > JOB_GUEST_STATE_MAX_BYTES)
    {
        let too_large = RecordError::GuestStateTooLarge {
            bytes,
            max: JOB_GUEST_STATE_MAX_BYTES,
        };
        return Err(StepError::Failed {
            failure: StepFailure::MalformedOutput(too_large.to_string()),
            context: format!("the step output of job row {row_doc_id}"),
        });
    }

    let scratch = scratch_of(&output);
    if !scratch.is_empty() {
        write_scratch(Path::new(&pin.cwd), &caller.tool_call_id, scratch)?;
    }
    if let JobStepOutput::Effects { effects } = &output {
        if !effects.interrupt.is_empty() {
            let row = read_step_row(&access, row_doc_id).await?;
            let slots = effects
                .interrupt
                .iter()
                .filter_map(|interrupt| {
                    let child = row
                        .children
                        .iter()
                        .filter(|child| child.slot == interrupt.slot)
                        .max_by_key(|child| child.attempt)?;
                    Some(SessionScope {
                        node_did: child.target.0.clone(),
                        session_id: job_session_id(&row.root, &child.slot, child.attempt),
                        requester_did: Some(caller.agent_did.clone()),
                    })
                })
                .collect::<Vec<_>>();
            let spawner = SessionScope {
                node_did: caller.node_did.clone(),
                session_id: caller.session_id.clone(),
                requester_did: lifecycle.requester_did().map(str::to_owned),
            };
            interrupt_slots(&runtime.node, &access, &caller.agent_did, &spawner, &slots).await?;
        }
    }
    if settlement_of(&output).is_some() {
        lifecycle.stage_plugin_receipt(Some(receipt.clone()));
    }

    let cause = SessionMessageCause {
        caller_node_did: caller.node_did.clone(),
        caller_agent_did: caller.agent_did.clone(),
        caller_session_id: caller.session_id.clone(),
        caller_requester_did: lifecycle.requester_did().map(str::to_owned),
        caller_request_id: caller.request_id.clone(),
        caller_request_doc_id: caller.request_doc_id.clone(),
        caller_hop: caller.request_hop,
        tool_call_id: caller.tool_call_id.clone(),
        tool_call_doc_id: row_doc_id.to_owned(),
        correlation: caller.correlation.clone(),
    };
    let staged = Mutex::new(Vec::new());
    let stepped = {
        let step = StepCommit {
            lifecycle: &*lifecycle,
            input: &input,
            pin: &pin,
            snapshot,
            output: &output,
            receipt: &receipt,
            cause: &cause,
            staged: &staged,
        };
        let step = &step;
        access
            .transact_write("plugin_job.run_step", |txn| {
                Box::pin(async move {
                    step.staged.lock().expect("staged requests lock").clear();
                    step_transaction(txn, runtime, step).await
                })
            })
            .await
    };
    let stepped = match stepped {
        Ok(stepped) => stepped,
        Err(error) => {
            if PublishedPluginReadError::error_chain_is_busy(error.as_ref()) {
                return Err(error.into());
            }
            if matches!(
                RecordError::in_error(&error),
                Some(RecordError::StaleRevision { .. })
            ) {
                return Ok(StepOutcome::Stale);
            }
            let staged = std::mem::take(&mut *staged.lock().expect("staged requests lock"));
            recover_step_commit(
                &runtime.node,
                Some(::identity::Did::new(caller.agent_did.clone()).map_err(anyhow::Error::from)?),
                error,
                &staged,
            )
            .await?;
            Stepped::Committed(None)
        }
    };
    match stepped {
        Stepped::Ended => Ok(StepOutcome::Refused(Refusal::Terminal)),
        Stepped::Stale => Ok(StepOutcome::Stale),
        Stepped::Refused(refusal, detail) => {
            lifecycle.stage_plugin_receipt(Some(receipt));
            let cause = match detail {
                Some(detail) => KillCause::FailClosedWithDetail(refusal, detail),
                None => KillCause::FailClosed(refusal),
            };
            kill(&access, lifecycle, cause).await?;
            Ok(StepOutcome::Refused(refusal))
        }
        Stepped::Stopped => {
            lifecycle.stage_plugin_receipt(Some(receipt));
            kill(&access, lifecycle, KillCause::Stop).await?;
            Ok(StepOutcome::Settled)
        }
        Stepped::Committed(Some(terminal)) => {
            lifecycle.finish_plugin_job_row(terminal).await?;
            Ok(StepOutcome::Settled)
        }
        Stepped::Committed(None) => Ok(StepOutcome::Committed),
    }
}

/// Row doc ids of every started step transaction run, so a test can see a
/// conflict re-run the whole transaction.
#[cfg(test)]
pub(super) static STEP_TRANSACTION_RUNS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The step a guest returned, as its transaction commits it: the row's
/// lifecycle, the input and pin it ran on from `snapshot`, its output
/// and receipt, the cause its staged requests carry, and the requests it
/// staged, kept for commit recovery.
struct StepCommit<'a> {
    lifecycle: &'a ToolCallLifecycle,
    input: &'a JobStepInput,
    pin: &'a JobPin,
    snapshot: StepSnapshot,
    output: &'a JobStepOutput,
    receipt: &'a PluginExecutionReceipt,
    cause: &'a SessionMessageCause,
    staged: &'a Mutex<Vec<gents_protocol::request_admission::AgentRequestCreate>>,
}

/// The step transaction: it re-reads every fact it admits against, so a
/// conflict re-runs it whole and writes nothing in memory.
async fn step_transaction(
    txn: &ConfigApplyTxn<'_>,
    runtime: &JobRuntime,
    step: &StepCommit<'_>,
) -> Result<Stepped> {
    let StepCommit {
        lifecycle,
        input,
        pin,
        snapshot,
        output,
        receipt,
        cause,
        staged,
    } = *step;
    let row_doc_id = input.job.row_doc_id.as_str();
    #[cfg(test)]
    STEP_TRANSACTION_RUNS
        .lock()
        .expect("step run log lock")
        .push(row_doc_id.to_owned());
    // (a) the row is running and its pin is unchanged.
    if read_lifecycle_state(txn, row_doc_id).await? != ToolCallState::Running.as_str() {
        return Ok(Stepped::Ended);
    }
    anyhow::ensure!(
        read_pin(txn, row_doc_id).await?.as_ref() == Some(pin),
        "the job_pin of {row_doc_id} changed during the step"
    );
    // (b) the input is still current; (e)'s compare-and-set is the authority.
    let stored = read_progress(txn, row_doc_id).await?;
    if stored.as_ref().map_or(0, |progress| progress.revision) != snapshot.revision {
        return Ok(Stepped::Stale);
    }
    // (c)
    let row = read_step_row_in_txn(txn, row_doc_id).await?;
    let session_stopped = gents_session::session::session_stopped_in_txn(
        txn,
        lifecycle.node_did(),
        lifecycle.session_id(),
        lifecycle.requester_did(),
    )
    .await?;
    if !super::super::recovery::step_commit_allowed(
        session_stopped,
        snapshot.terminal_children,
        terminal_count(&row) as u32,
    ) {
        return Ok(if session_stopped {
            Stepped::Stopped
        } else {
            Stepped::Stale
        });
    }
    let (ctx, installed) = step_context(txn, runtime, input, pin, output, lifecycle).await?;
    let admitted = match admit_step(&ctx, &row, output) {
        Ok(admitted) => admitted,
        Err(refusal) => return Ok(Stepped::Refused(refusal.refusal, refusal.detail)),
    };
    if let JobStepOutput::Effects { effects } = output {
        let fresh = fresh_spawns(&ctx, &row, output);
        let job = JobContext {
            ctx: &ctx,
            row: &row,
            cause,
            goals: runtime.session_goals.as_ref(),
        };
        let created = stage_recorded_effects_in_txn(txn, &job, &fresh, effects).await?;
        *staged.lock().expect("staged requests lock") = created;
    }
    // (d)
    let writes = writes_of(output);
    if !writes.is_empty() {
        let grant = installed
            .as_ref()
            .and_then(InstalledPlugin::data_grant)
            .with_context(|| {
                format!(
                    "plugin {} declares no data, so its step cannot write",
                    pin.plugin_ref
                )
            })?;
        let stamps = StampContext::JobStep {
            caller_did: input.caller.agent_did.clone(),
            session_id: input.caller.session_id.clone(),
            request_doc_id: input.caller.request_doc_id.clone(),
            tool_call_doc_id: row_doc_id.to_owned(),
            job_row_doc_id: row_doc_id.to_owned(),
            chain_root_doc_id: pin.chain_root_doc_id.clone(),
        };
        let agent_identity =
            runtime.agent_identity(&input.caller.node_did, &input.caller.agent_did)?;
        let actor = ::identity::Did::new(agent_identity.did().to_owned())?;
        gents_plugin_exec::application_write::apply_plugin_writes_in_txn(
            txn,
            &actor,
            &grant,
            &stamps,
            writes.to_vec(),
        )
        .await?;
    }
    // (e)
    let guest = progress_of(output)
        .cloned()
        .or_else(|| stored.clone())
        .with_context(|| format!("job row {row_doc_id} has no progress to carry"))?;
    let budget = stored.map_or_else(|| guest.budget.clone(), |progress| progress.budget);
    write_progress_in_txn(
        txn,
        row_doc_id,
        snapshot.revision,
        guest,
        HostProgressFacts {
            spawned: admitted.spent,
            budget,
            observed_terminal_children: admitted.observed_terminal,
            state: JobState::Running,
            pause_reason: None,
        },
    )
    .await?;
    write_step_state_in_txn(txn, row_doc_id, receipt, None, guest_state_of(output)).await?;
    // (f)
    let Some(settlement) = settlement_of(output) else {
        return Ok(Stepped::Committed(None));
    };
    Ok(Stepped::Committed(
        settle_plugin_job_in_txn(txn, lifecycle, settlement, false).await?,
    ))
}

/// Fails the job closed with `refusal`, the step having committed nothing.
async fn fail_closed(
    access: &ConfigAccess,
    lifecycle: &mut ToolCallLifecycle,
    refusal: Refusal,
) -> Result<StepOutcome> {
    kill(access, lifecycle, KillCause::FailClosed(refusal)).await?;
    Ok(StepOutcome::Refused(refusal))
}
