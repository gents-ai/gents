//! Lean `Triggers.ManualRun`: firing one Task now, for every client.

use gents_documents::{
    read_desired_state_typed_in_txn, read_desired_state_typed_record_in_txn, Agent, Task,
    TriggerSource,
};
use gents_protocol::operations::task::{
    CommandTaskRunRecord, ScheduleRunDecision, TaskMatches, TaskOperationError, TaskPresence,
    TaskRunDecision, TaskRunInput, TaskTitleKind,
};
use gents_session::task_run::{RunnableTask, TaskRunOptions, TaskRunOutput};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;

type Result<T, E = TaskOperationError> = std::result::Result<T, E>;

/// Lean `Triggers.ManualRun.runDecision`.
pub fn run_decision(task: TaskPresence, agent: TaskPresence, command: bool) -> TaskRunDecision {
    match (task, command, agent) {
        (TaskPresence::Missing, _, _) => TaskRunDecision::TaskMissing,
        (TaskPresence::Disabled, _, _) => TaskRunDecision::TaskDisabled,
        (TaskPresence::Enabled, true, _) => TaskRunDecision::Run,
        (TaskPresence::Enabled, false, TaskPresence::Missing) => TaskRunDecision::AgentMissing,
        (TaskPresence::Enabled, false, TaskPresence::Disabled) => TaskRunDecision::AgentDisabled,
        (TaskPresence::Enabled, false, TaskPresence::Enabled) => TaskRunDecision::Run,
    }
}

/// Lean `Triggers.ManualRun.commandOptionsAllowed`.
pub fn command_options_allowed(has_session: bool, has_continue: bool, has_args: bool) -> bool {
    !has_session && !has_continue && !has_args
}

/// Lean `Triggers.ManualRun.scheduleDecision`.
pub fn schedule_decision(
    schedules: TaskMatches,
    enabled_triggers: TaskMatches,
) -> ScheduleRunDecision {
    match (schedules, enabled_triggers) {
        (TaskMatches::None, _) => ScheduleRunDecision::ScheduleMissing,
        (TaskMatches::Many, _) => ScheduleRunDecision::ScheduleAmbiguous,
        (TaskMatches::One, TaskMatches::None) => ScheduleRunDecision::NoEnabledTrigger,
        (TaskMatches::One, TaskMatches::Many) => ScheduleRunDecision::ManyEnabledTriggers,
        (TaskMatches::One, TaskMatches::One) => ScheduleRunDecision::Run,
    }
}

/// Lean `Triggers.ManualRun.sessionTitle`.
pub fn session_title_kind(continues_session: bool, goal_backed: bool) -> TaskTitleKind {
    if continues_session {
        TaskTitleKind::Unchanged
    } else if goal_backed {
        TaskTitleKind::Goal
    } else {
        TaskTitleKind::Run
    }
}

/// Loads the Task for firing: it and the Agent that answers it are enabled
/// under `node_did`, read as whoever `access` acts for.
pub async fn runnable(
    access: &ConfigAccess,
    node_did: &str,
    task_id: &str,
) -> Result<RunnableTask> {
    let (task, agent) = access
        .transact_write("task_run.read", |txn| {
            Box::pin(async move {
                let Some((doc_id, task)) = read_desired_state_typed_record_in_txn::<Task>(
                    txn,
                    Collection::Task,
                    node_did,
                    task_id,
                )
                .await?
                else {
                    return Ok::<_, anyhow::Error>((None, None));
                };
                if task.command.is_some() {
                    return Ok((Some((doc_id, task)), None));
                }
                let agent = read_desired_state_typed_in_txn::<Agent>(
                    txn,
                    Collection::Agent,
                    node_did,
                    &task.agent_did,
                )
                .await?;
                Ok((Some((doc_id, task)), agent))
            })
        })
        .await
        .map_err(passthrough)?;
    let decision = run_decision(
        TaskPresence::of(task.as_ref().map(|(_, task)| task.enabled)),
        TaskPresence::of(agent.as_ref().map(|agent| agent.enabled)),
        task.as_ref()
            .is_some_and(|(_, task)| task.command.is_some()),
    );
    match (decision, task) {
        (TaskRunDecision::Run, Some((doc_id, task))) => Ok(RunnableTask { task, doc_id }),
        (TaskRunDecision::TaskDisabled, Some((_, task))) => {
            Err(TaskOperationError::TaskDisabled(task.task_id))
        }
        (TaskRunDecision::AgentDisabled, Some((_, task))) => {
            Err(TaskOperationError::AgentDisabled(task.agent_did))
        }
        (TaskRunDecision::AgentMissing, Some((_, task))) => Err(TaskOperationError::AgentMissing {
            agent_did: task.agent_did,
            node_did: node_did.to_owned(),
        }),
        _ => Err(TaskOperationError::TaskMissing {
            task_id: task_id.to_owned(),
            node_did: node_did.to_owned(),
        }),
    }
}

/// Fires `runnable` once, now, signed as `signer`, which must be the actor
/// `access` acts for, and admits it through the Task delivery owner.
pub async fn fire(
    access: &ConfigAccess,
    node_did: &str,
    signer: &dyn NodeIdentity,
    runnable: RunnableTask,
    options: &TaskRunOptions,
) -> Result<TaskRunOutput> {
    if !options.args.is_object() {
        return Err(TaskOperationError::ArgsNotObject(options.args.clone()));
    }
    #[cfg(feature = "embedded-node")]
    if runnable.task.command.is_some() || !runnable.task.hooks.is_empty() {
        if let Some(node) = access.local_node() {
            let can_launch =
                gents_store::identity::actor_holds_node_update(node, node_did, signer.did())
                    .await
                    .map_err(|error| passthrough(anyhow::Error::from(error)))?;
            if !can_launch {
                return Err(passthrough(anyhow::anyhow!(
                    "command and hook Tasks require Node administrator standing (`nodes#update`)"
                )));
            }
        }
    }
    if runnable.task.command.is_some() {
        let has_args = options
            .args
            .as_object()
            .is_some_and(|object| !object.is_empty());
        if !command_options_allowed(
            options.session_id.is_some(),
            options.continue_session.is_some(),
            has_args,
        ) {
            return Err(TaskOperationError::CommandTaskOptions(
                runnable.task.task_id,
            ));
        }
        return crate::triggers::task_run::enqueue_command_task_run(access, node_did, runnable)
            .await
            .map_err(passthrough);
    }
    let goal_backed = runnable.task.goal_objective_template.is_some();
    if goal_backed && options.session_id.is_none() {
        return Err(TaskOperationError::StableKeyRequired(
            runnable.task.task_id.clone(),
        ));
    }
    if !goal_backed && options.session_id.is_some() && options.continue_session.is_some() {
        return Err(TaskOperationError::SessionLabelAndContinue);
    }
    crate::triggers::task_run::enqueue_task_run(access, node_did, signer, runnable, options)
        .await
        .map_err(passthrough)
}

/// Reads a manual `CommandTaskRun` document filed under the canonical `Node`
/// for `(node_did, run_id)` as whoever `access` acts for.
pub async fn load_command_run(
    access: &ConfigAccess,
    node_did: &str,
    run_id: &str,
) -> Result<Option<CommandTaskRunRecord>> {
    use gents_protocol::document_query::{
        fields::{command_task_run as fields, node as node_fields},
        rows, Filter, Query, Selection,
    };
    let node_query = Query::select(Selection::doc_id())
        .filter(Filter::eq(node_fields::NODE_DID, node_did))
        .limit(2)
        .render();
    let node_response = access.read(&node_query).await.map_err(passthrough)?;
    let node_rows = rows(&node_response, gents_protocol::schemas::NODE_NAME);
    let [node_row] = node_rows else {
        return Ok(None);
    };
    let Some(node_doc_id) = node_row["_docID"].as_str().filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    let rendered = Query::select(
        Selection::doc_id()
            .field(fields::RUN_ID)
            .field(fields::NODE_DID)
            .field(fields::TASK_ID)
            .field(fields::TASK_DOC_ID)
            .field(fields::REQUESTER_DID)
            .field(fields::STATE)
            .field(fields::EXIT_CODE)
            .field(fields::OUTPUT_TAIL)
            .field(fields::ERROR)
            .field(fields::CREATED_AT)
            .field(fields::STARTED_AT)
            .field(fields::FINISHED_AT),
    )
    .filter(
        Filter::eq(fields::NODE_ID, node_doc_id)
            .and(Filter::eq(fields::NODE_DID, node_did))
            .and(Filter::eq(fields::RUN_ID, run_id)),
    )
    .limit(2)
    .render();
    let response = access.read(&rendered).await.map_err(passthrough)?;
    let matched = rows(&response, gents_protocol::schemas::COMMAND_TASK_RUN_NAME);
    let [row] = matched else {
        return Ok(None);
    };
    let record: CommandTaskRunRecord = serde_json::from_value(row.clone()).map_err(passthrough)?;
    Ok(Some(record))
}

/// Waits for a manual `CommandTaskRun` to reach a terminal state.
pub async fn wait_command_run(
    access: &ConfigAccess,
    node_did: &str,
    run_id: &str,
    timeout_secs: u64,
    poll_secs: u64,
) -> Result<CommandTaskRunRecord> {
    let deadline = nuclei::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    let period = std::time::Duration::from_secs(poll_secs.max(1));
    let mut poll = nuclei::time::interval_at(nuclei::time::Instant::now() + period, period);
    poll.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    let mut last_state = String::from("missing");
    loop {
        let loaded =
            match nuclei::time::timeout_at(deadline, load_command_run(access, node_did, run_id))
                .await
            {
                Ok(result) => result?,
                Err(_) => {
                    return Err(TaskOperationError::CommandRunTimedOut {
                        run_id: run_id.to_owned(),
                        timeout_secs,
                        last_state,
                    });
                }
            };
        if let Some(record) = loaded {
            if record.is_terminal() {
                return Ok(record);
            }
            last_state = record.state;
        }
        if nuclei::time::timeout_at(deadline, poll.tick())
            .await
            .is_err()
        {
            return Err(TaskOperationError::CommandRunTimedOut {
                run_id: run_id.to_owned(),
                timeout_secs,
                last_state,
            });
        }
    }
}

pub async fn run(
    access: &ConfigAccess,
    node_did: &str,
    signer: &dyn NodeIdentity,
    input: &TaskRunInput,
) -> Result<TaskRunOutput> {
    let task = runnable(access, node_did, &input.task_id).await?;
    fire(
        access,
        node_did,
        signer,
        task,
        &TaskRunOptions {
            args: input.args.clone(),
            session_id: input.session_id.clone(),
            continue_session: input.continue_session.clone(),
        },
    )
    .await
}

/// The Task that running `schedule_id` now runs: the Task of its one enabled
/// Trigger under `node_did`.
pub async fn scheduled_task(
    access: &ConfigAccess,
    node_did: &str,
    schedule_id: &str,
) -> Result<String> {
    use gents_protocol::document_query::{fields, rows, Filter, Query, QuerySet, Selection};
    let schedules = Query::select(Selection::doc_id())
        .filter(
            Filter::eq(fields::schedule::NODE_DID, node_did)
                .and(Filter::eq(fields::schedule::SCHEDULE_ID, schedule_id)),
        )
        .limit(2);
    let triggers = Query::select(
        Selection::doc_id()
            .field(fields::trigger::TASK_ID)
            .field(fields::trigger::SOURCE),
    )
    .filter(
        Filter::eq(fields::trigger::NODE_DID, node_did)
            .and(Filter::eq(fields::trigger::ENABLED, true)),
    );
    let response = access
        .read(&QuerySet::new().plain(&schedules).plain(&triggers).render())
        .await
        .map_err(passthrough)?;
    let mut tasks = rows(&response, "Trigger").iter().filter_map(|trigger| {
        let source = serde_json::from_value::<TriggerSource>(trigger["source"].clone()).ok()?;
        matches!(source, TriggerSource::Schedule { schedule_id: id } if id == schedule_id)
            .then(|| trigger["task_id"].as_str().map(ToOwned::to_owned))
            .flatten()
    });
    let (task, another) = (tasks.next(), tasks.next());
    let enabled_triggers =
        TaskMatches::of(usize::from(task.is_some()) + usize::from(another.is_some()));
    let decision = schedule_decision(
        TaskMatches::of(rows(&response, "Schedule").len()),
        enabled_triggers,
    );
    match (decision, task) {
        (ScheduleRunDecision::Run, Some(task)) => Ok(task),
        (ScheduleRunDecision::ScheduleAmbiguous, _) => Err(TaskOperationError::ScheduleAmbiguous {
            schedule_id: schedule_id.to_owned(),
            node_did: node_did.to_owned(),
        }),
        (ScheduleRunDecision::NoEnabledTrigger, _) => {
            Err(TaskOperationError::NoEnabledTrigger(schedule_id.to_owned()))
        }
        (ScheduleRunDecision::ManyEnabledTriggers, _) => Err(
            TaskOperationError::ManyEnabledTriggers(schedule_id.to_owned()),
        ),
        _ => Err(TaskOperationError::ScheduleMissing {
            schedule_id: schedule_id.to_owned(),
            node_did: node_did.to_owned(),
        }),
    }
}

fn passthrough<E>(error: E) -> TaskOperationError
where
    E: Into<anyhow::Error>,
{
    TaskOperationError::Passthrough(gents_protocol::error_chain::PassedThrough::new(Into::<
        anyhow::Error,
    >::into(
        error
    )))
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn run_decision_matches_lean() {
        gents_lean_vocab::families::triggers_manual_run_run_decision::replay(|i| {
            run_decision(i.task, i.agent, i.command)
        });
    }

    #[test]
    fn command_options_allowed_matches_lean() {
        gents_lean_vocab::families::triggers_manual_run_command_options_allowed::replay(|i| {
            command_options_allowed(i.has_session, i.has_continue, i.has_args)
        });
    }

    #[test]
    fn schedule_decision_matches_lean() {
        gents_lean_vocab::families::triggers_manual_run_schedule_decision::replay(|i| {
            schedule_decision(i.schedules, i.enabled_triggers)
        });
    }

    #[test]
    fn session_title_matches_lean() {
        gents_lean_vocab::families::triggers_manual_run_session_title::replay(|i| {
            session_title_kind(i.continues_session, i.goal_backed)
        });
    }
}
