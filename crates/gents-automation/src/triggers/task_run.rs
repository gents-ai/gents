//! Firing one Task on demand: render its prompt and goal, sign the request as
//! the actor `access` acts for, admit it through the Task delivery owner.
//! Every client reaches it through `crate::operations::task`.

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use gents_protocol::operations::task::TaskTitleKind;
use gents_protocol::request_input::RequestInput;
use gents_protocol::row::AgentRequestRow;
use serde_json::Value;

use crate::goal::{load_canonical_goal_in_txn, prepare_client_goal_input, task_assignment_goal_id};
use gents_documents::task_goal_declaration::validate_task_goal_declaration;
use gents_documents::template::{
    render_manual_template, render_template, task_node_ctx, TemplateScope,
};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_tools::task_run::{RunnableTask, TaskRunOptions, TaskRunOutput, TaskRunService};

/// Enqueues a manual run of a command Task by creating a governed
/// `CommandTaskRun` document parented to the target `Node` (`parent->update`
/// create gate) and granting `runtime_writer` to the hosting Node DID in the
/// same transaction.
pub async fn enqueue_command_task_run(
    access: &ConfigAccess,
    node_did: &str,
    runnable: RunnableTask,
) -> Result<TaskRunOutput> {
    let actor_did = access
        .actor_did()
        .context("Task invocation requires an authenticated client identity")?;
    let RunnableTask {
        task,
        doc_id: task_doc_id,
    } = runnable;
    anyhow::ensure!(
        task.command.is_some(),
        "Task {} is not a command Task",
        task.task_id
    );
    let task_id = task.task_id;
    let run_id = uuid::Uuid::new_v4().to_string();
    let created_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let runtime_did = identity::Did::new(node_did)?;
    let doc_id = access
        .transact_signed_conflict_rebuild("task_run.command_enqueue", |txn| {
            let run_id = &run_id;
            let task_id = &task_id;
            let task_doc_id = &task_doc_id;
            let actor_did = &actor_did;
            let created_at = &created_at;
            let runtime_did = &runtime_did;
            Box::pin(async move {
                let Some((node_doc_id, _)) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Node,
                    node_did,
                    node_did,
                )
                .await?
                else {
                    anyhow::bail!("node {node_did} was not found");
                };
                let input = serde_json::json!({
                    "_nodeID": node_doc_id,
                    "run_id": run_id,
                    "node_did": node_did,
                    "task_id": task_id,
                    "task_doc_id": task_doc_id,
                    "requester_did": actor_did,
                    "state": "pending",
                    "created_at": created_at,
                });
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: CommandTaskRunMutationInputArg!) { create_CommandTaskRun(input: $input) { _docID } }",
                        &serde_json::json!({ "input": input }),
                        gents_protocol::schemas::COMMAND_TASK_RUN,
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(
                    &created,
                    gents_protocol::schemas::COMMAND_TASK_RUN_NAME,
                )?;
                txn.add_actor_relationship(
                    gents_protocol::schemas::COMMAND_TASK_RUN_NAME,
                    &doc_id,
                    "runtime_writer",
                    runtime_did,
                )
                .await?;
                Ok::<_, anyhow::Error>(doc_id)
            })
        })
        .await?;
    Ok(TaskRunOutput {
        task_id,
        agent_did: String::new(),
        node_did: node_did.to_owned(),
        request_id: run_id,
        session_id: String::new(),
        request_doc_id: doc_id,
        input: RequestInput::default(),
        status: "pending",
        duplicate: false,
        command_run: true,
    })
}

/// Fires `task` once, now: renders its prompt and goal with `options.args`,
/// signs the request as `signer`, which must be the actor `access` acts for,
/// and admits it through the Task delivery owner.
pub async fn enqueue_task_run(
    access: &ConfigAccess,
    node_did: &str,
    signer: &dyn NodeIdentity,
    runnable: RunnableTask,
    options: &TaskRunOptions,
) -> Result<TaskRunOutput> {
    anyhow::ensure!(
        runnable.task.command.is_none(),
        "command Tasks run through enqueue_command_task_run"
    );
    anyhow::ensure!(
        options.args.is_object(),
        "task args must be a JSON object (got: {})",
        options.args
    );
    let actor_did = access
        .actor_did()
        .context("Task invocation requires an authenticated client identity")?;
    let RunnableTask {
        task,
        doc_id: task_doc_id,
    } = runnable;
    let task_id = task.task_id.clone();
    let emit_outcome = task.emit_outcome;
    let task_label = task
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or(&task_id)
        .to_owned();
    let agent_did = task.agent_did;
    let prompt_template = task.prompt_template;
    let goal_objective_template = task.goal_objective_template;
    let goal_token_budget = task.goal_token_budget;
    let goal_max_infrastructure_retries = task.goal_max_infrastructure_retries;
    validate_task_goal_declaration(
        goal_objective_template.as_deref(),
        goal_token_budget,
        gents_protocol::goal::GoalLimits {
            max_infrastructure_retries: goal_max_infrastructure_retries,
        },
    )?;

    let invocation_key = resolve_invocation_key(
        &task_id,
        goal_objective_template.is_some(),
        goal_objective_template
            .as_ref()
            .and(options.session_id.as_deref()),
    )?;
    let identity = gents_protocol::trigger_delivery::FireIdentity {
        owner_did: node_did.to_owned(),
        trigger_id: format!("manual:{task_id}:{invocation_key}"),
        source_collection: "Task".into(),
        source_doc_id: task_doc_id,
        source_update_cid: None,
    };
    let fire_key = crate::triggers::task_fire_key(&identity);
    let request_id = format!("trigger-request:{fire_key}");
    anyhow::ensure!(
        goal_objective_template.is_some()
            || options.session_id.is_none()
            || options.continue_session.is_none(),
        "ordinary Tasks accept either a session label or an existing session to continue, not both"
    );
    let session_id = match options.continue_session.as_deref() {
        Some(id) => {
            anyhow::ensure!(
                !id.trim().is_empty(),
                "--continue-session must not be empty"
            );
            id.to_owned()
        }
        None => options
            .session_id
            .as_ref()
            .filter(|id| goal_objective_template.is_none() && !id.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| format!("trigger-session:{fire_key}")),
    };
    let admitted = lookup_request_by_retry_key(access, node_did, &fire_key).await?;
    let prior_created_at = admitted
        .as_ref()
        .map(|request| {
            anyhow::ensure!(
                request.request_id == request_id,
                "Task fire identity conflicts with request ID"
            );
            request
                .created_at
                .clone()
                .context("Task fire request is missing created_at")
        })
        .transpose()?;
    let now = prior_created_at
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    let (node_scope, ctx_scope) = task_node_ctx(node_did, &agent_did, &now);
    let scope = TemplateScope {
        session: Some(serde_json::json!({"session_id": session_id})),
        request: Some(serde_json::json!({"request_id": request_id})),
        event: serde_json::json!({
            "fired_at": now,
            "trigger_id": serde_json::Value::Null,
            "trigger_kind": "manual",
        }),
        doc: None,
        args: Some(options.args.clone()),
        group: None,
        node: node_scope,
        ctx: ctx_scope,
    };
    let content = render_manual_template(&task_id, &prompt_template, &scope)?;
    let rendered_goal_objective = goal_objective_template
        .as_deref()
        .map(|template| {
            render_template(template, &scope)
                .map_err(|e| anyhow!("render goal template for task {}: {e}", task_id))
        })
        .transpose()?;
    if rendered_goal_objective
        .as_deref()
        .is_some_and(|objective| objective.trim().is_empty())
    {
        anyhow::bail!("Task {} rendered an empty goal objective", task_id);
    }

    let (content, mut input) =
        gents_documents::skills::content_and_input_with_prompt_selected_skill_ids(None, &content);
    input.initial_title = match crate::operations::task::session_title_kind(
        options.continue_session.is_some(),
        rendered_goal_objective.is_some(),
    ) {
        TaskTitleKind::Unchanged => None,
        TaskTitleKind::Run => Some(gents_session::request::lifecycle::task_session_title(
            &task_label,
        )),
        TaskTitleKind::Goal => Some(gents_session::request::lifecycle::task_goal_session_title(
            &task_label,
            &fire_key,
        )),
    }
    .map(|text| gents_protocol::session::SessionTitle {
        text,
        source: gents_protocol::session::SessionTitleSource::Task,
    });
    let target = TaskRunTarget {
        node_did,
        session_id: &session_id,
        goal_backed: rendered_goal_objective.is_some(),
        admitted: admitted.as_ref(),
    };
    let input = prepare_task_run_input(
        access,
        signer,
        target,
        options.continue_session.is_some(),
        input,
    )
    .await?;
    let goal_id = prepare_task_run_goal_id(access, target).await?;
    let requester_did =
        gents_session::session::client_requester_scope(access, node_did, &session_id, &actor_did)
            .await?;
    let admission =
        gents_protocol::request_admission::AgentRequestAdmissionRecord::client(&actor_did);
    let create = gents_session::request::lifecycle::build_signed_client_request(
        access,
        gents_session::request::lifecycle::RequestSpec {
            input: input.clone(),
            trigger_lineage: gents_session::request::lifecycle::TriggerLineage {
                trigger_kind: Some("manual".to_string()),
                ..Default::default()
            },
            retry_key: Some(fire_key.clone()),
            ..gents_session::request::lifecycle::RequestSpec::new(
                gents_protocol::request_admission::RequestPurpose::Normal,
                gents_session::request::lifecycle::RequestIdentity {
                    request_id: request_id.clone(),
                    node_did: node_did.to_owned(),
                    requester_did: Some(requester_did),
                    agent_did: agent_did.clone(),
                    session_id: session_id.clone(),
                    content: content.clone(),
                    execution_origin:
                        gents_session::request::lifecycle::ExecutionOrigin::Interactive,
                    created_at: now.clone(),
                },
                admission,
            )
        },
        gents_session::request::lifecycle::RequestSigner::Identity(signer),
    )
    .await?;
    let fire = gents_protocol::trigger_delivery::TriggerFire {
        fire_key,
        identity,
        task_id: task_id.clone(),
        request_id: request_id.clone(),
        session_id: session_id.clone(),
        goal_id,
        goal_objective: rendered_goal_objective,
        goal_token_budget,
        goal_max_infrastructure_retries,
        goal_assignment_applied: false,
        emit_outcome,
        queued_serial: false,
        source_handoff_id: Some(invocation_key),
        reply_session_id: None,
        shard_id: None,
        attempt: None,
        created_at: now,
    };
    let admitted = crate::triggers::write_task_delivery(
        access,
        &fire,
        options.continue_session.is_some(),
        &create,
    )
    .await?;

    let (agent_did, input) = if admitted.duplicate {
        let persisted = lookup_request_by_retry_key(access, node_did, &fire.fire_key)
            .await?
            .context("duplicate Task fire is missing its admitted request")?;
        (
            persisted
                .agent_did
                .context("admitted Task request lacks agent_did")?,
            persisted.input.unwrap_or_default(),
        )
    } else {
        (agent_did, input)
    };
    Ok(TaskRunOutput {
        task_id,
        agent_did,
        node_did: node_did.to_owned(),
        request_id: admitted.request.request_id,
        session_id: admitted.request.session_id,
        request_doc_id: admitted.request.doc_id,
        input,
        status: if admitted.duplicate {
            "duplicate"
        } else {
            "pending"
        },
        duplicate: admitted.duplicate,
        command_run: false,
    })
}

pub fn resolve_invocation_key(
    task_id: &str,
    goal_backed: bool,
    stable_key: Option<&str>,
) -> Result<String> {
    match stable_key {
        Some(key) => {
            anyhow::ensure!(!key.trim().is_empty(), "--session-id must not be empty");
            Ok(key.to_owned())
        }
        None if goal_backed => anyhow::bail!(
            "Task {task_id} declares a durable goal; pass --session-id with a stable invocation identity so retries converge"
        ),
        None => Ok(uuid::Uuid::new_v4().to_string()),
    }
}

/// The session a Task run targets, whether the Task declares a Goal, and the
/// request already admitted under the run's fire key, if any.
#[derive(Clone, Copy)]
pub struct TaskRunTarget<'a> {
    pub node_did: &'a str,
    pub session_id: &'a str,
    pub goal_backed: bool,
    pub admitted: Option<&'a AgentRequestRow>,
}

pub async fn prepare_task_run_input(
    access: &ConfigAccess,
    verifier: &dyn NodeIdentity,
    target: TaskRunTarget<'_>,
    continue_existing: bool,
    input: RequestInput,
) -> Result<RequestInput> {
    let TaskRunTarget {
        node_did,
        session_id,
        goal_backed,
        admitted,
    } = target;
    if let Some(admitted) = admitted {
        let actor = access
            .actor_did()
            .context("Task invocation requires an authenticated client identity")?;
        anyhow::ensure!(
            admitted.node_did.as_deref() == Some(node_did)
                && admitted.admission_signer_did.as_deref() == Some(actor.as_str())
                && admitted.session_id.as_deref() == Some(session_id),
            "admitted Task input differs from its owner/session"
        );
        return Ok(admitted.input.clone().unwrap_or_default());
    }
    if goal_backed || !continue_existing {
        return Ok(input);
    }
    prepare_client_goal_input(access, verifier, node_did, session_id, input).await
}

/// Duplicate admission preserves the stored fire, so an untagged signed receipt
/// must not infer its original Task Goal identity from the current Goal row.
pub async fn prepare_task_run_goal_id(
    access: &ConfigAccess,
    target: TaskRunTarget<'_>,
) -> Result<Option<String>> {
    let TaskRunTarget {
        node_did,
        session_id,
        goal_backed,
        admitted,
    } = target;
    if let Some(admitted) = admitted {
        return Ok(admitted
            .input
            .as_ref()
            .and_then(|input| input.goal_assignment.as_ref())
            .map(|reference| reference.goal_id.clone()));
    }
    if !goal_backed {
        return Ok(None);
    }
    access
        .transact_readonly("cli.task_run.goal_identity", |txn| {
            Box::pin(async move {
                let current = load_canonical_goal_in_txn(txn, node_did, session_id).await?;
                Ok(Some(task_assignment_goal_id(
                    current.as_ref().map(|goal| goal.goal_id.as_str()),
                    node_did,
                    session_id,
                )))
            })
        })
        .await
}

pub async fn lookup_request_by_retry_key(
    access: &ConfigAccess,
    node_did: &str,
    retry_key: &str,
) -> Result<Option<AgentRequestRow>> {
    let actor = access
        .actor_did()
        .context("Task invocation requires an authenticated client identity")?;
    let query = format!(
        r#"query {{
            AgentRequest(filter: {{ node_did: {{ _eq: "{owner}" }}, admission_signer_did: {{ _eq: "{actor}" }}, retry_key: {{ _eq: "{key}" }} }}, limit: 2) {{
                {signed_fields}
            }}
        }}"#,
        actor = escape_graphql_string(&actor),
        key = escape_graphql_string(retry_key),
        owner = escape_graphql_string(node_did),
        signed_fields = gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
    );
    let response = access.execute(&query).await?;
    if let Some(errors) = response.get("errors").and_then(Value::as_array) {
        if !errors.is_empty() {
            anyhow::bail!("lookup Task fire request failed: {errors:?}");
        }
    }
    let rows = response
        .get("data")
        .and_then(|data| data.get("AgentRequest"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if rows.len() > 1 {
        anyhow::bail!("Task fire retry_key resolved to multiple AgentRequest rows");
    }
    rows.first()
        .cloned()
        .map(|row| {
            let row: AgentRequestRow = serde_json::from_value(row)
                .context("decoding Task fire canonical AgentRequest row")?;
            gents_store::identity::request_receipt::verify_request_receipt_signature(&row)?;
            Ok(row)
        })
        .transpose()
}

/// The Task runtime handed to tools that sit below the Task delivery owner.
#[derive(Debug, Default, Clone, Copy)]
pub struct TaskRuns;

#[async_trait]
impl TaskRunService for TaskRuns {
    async fn read_runnable_task(
        &self,
        access: &ConfigAccess,
        node_did: &str,
        task_id: &str,
    ) -> Result<RunnableTask> {
        Ok(crate::operations::task::runnable(access, node_did, task_id).await?)
    }

    async fn enqueue_task_run(
        &self,
        access: &ConfigAccess,
        node_did: &str,
        signer: &dyn NodeIdentity,
        runnable: RunnableTask,
        options: &TaskRunOptions,
    ) -> Result<TaskRunOutput> {
        Ok(crate::operations::task::fire(access, node_did, signer, runnable, options).await?)
    }
}
