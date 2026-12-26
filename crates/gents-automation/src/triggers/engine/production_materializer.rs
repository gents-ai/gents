use std::pin::Pin;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::watch;

use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;

use crate::triggers::engine::{FireMaterialization, MaterializeError, MaterializerHandle};
use crate::triggers::runtime_snapshot::ActiveRuntimeSnapshot;
use gents_documents::automation::ResolvedTask;
use gents_documents::task_delivery::TriggerKind;
use gents_session::request::lifecycle::{ExecutionOrigin, TriggerLineage, WorkspaceLineage};
use gents_store::graphql::{escape_graphql_string, rows};

type ResolvedAgent = (
    String,
    String,
    u64,
    String,
    Arc<dyn gents_store::identity::NodeIdentity>,
);

pub struct ProductionMaterializer {
    node: Arc<EmbeddedNode>,
    snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
}

impl ProductionMaterializer {
    pub fn new(
        node: Arc<EmbeddedNode>,
        snapshot_rx: watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
    ) -> Self {
        Self { node, snapshot_rx }
    }

    fn trigger_access(&self, trigger_id: &str) -> Result<gents_store::config_client::ConfigAccess> {
        let snapshot = self.snapshot_rx.borrow();
        let task = snapshot
            .active_event_triggers
            .get(trigger_id)
            .map(|trigger| &trigger.task)
            .or_else(|| {
                snapshot
                    .active_schedules
                    .get(trigger_id)
                    .map(|schedule| &schedule.task)
            })
            .with_context(|| {
                let (_, logical_trigger_id) =
                    gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
                format!("trigger {logical_trigger_id} has no configured agent")
            })?;
        Self::agent_access(&self.node, &snapshot, &task.agent_did)
    }

    fn agent_access(
        node: &Arc<EmbeddedNode>,
        snapshot: &ActiveRuntimeSnapshot,
        agent_did: &str,
    ) -> Result<gents_store::config_client::ConfigAccess> {
        let agent = snapshot
            .agent(agent_did)
            .with_context(|| format!("trigger agent {agent_did} is not loaded"))?;
        anyhow::ensure!(
            agent.agent_identity.did() == agent.agent_did,
            "trigger agent identity is inconsistent"
        );
        Ok(
            gents_store::config_client::ConfigAccess::local_managed_agent(
                node.clone(),
                ::identity::Did::new(agent.agent_did.clone())
                    .context("trigger agent DID is invalid")?,
                agent.agent_identity.as_ref(),
            )?,
        )
    }

    fn resolve_agent(&self, task: &ResolvedTask) -> Result<ResolvedAgent> {
        let snapshot = self.snapshot_rx.borrow().clone();
        let agent = snapshot.agent(&task.agent_did).ok_or_else(|| {
            let reason = snapshot
                .unavailable_public_message(&task.agent_did)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("agent {} is not loaded", task.agent_did));
            anyhow!("resolving agent for task {}: {reason}", task.task_id)
        })?;
        anyhow::ensure!(
            agent.agent_identity.did() == agent.agent_did,
            "runtime snapshot has an inconsistent agent identity"
        );
        let backend_id = agent
            .backend_id
            .as_deref()
            .map(str::to_owned)
            .ok_or_else(|| {
                anyhow!(
                    "agent {} has no backend binding; scheduled fires require a backend",
                    agent.agent_did
                )
            })?;
        Ok((
            agent.agent_did.clone(),
            agent.node_did().to_string(),
            agent.deadline_duration.as_secs(),
            backend_id,
            agent.agent_identity.clone(),
        ))
    }
}

/// The AgentRequest rows of `rendered` this Agent created. Every fire it
/// admits files its own request; another creator's request naming the Agent,
/// the Trigger or the fire is not one.
pub(super) async fn own_requests(
    access: &gents_store::config_client::ConfigAccess,
    rendered: &gents_protocol::document_query::Rendered,
) -> Result<serde_json::Value> {
    access
        .transact_readonly("trigger.own_requests", |txn| {
            Box::pin(async move {
                let mut response = txn.run(rendered).await?;
                txn.retain_rows_owned_by_actor(&mut response, "AgentRequest")
                    .await?;
                Ok(response)
            })
        })
        .await
}

pub async fn recover_workspace_binding_pending_requests(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    agent_identities: &[Arc<dyn gents_store::identity::NodeIdentity>],
) -> Result<usize> {
    // A pending request is its working Agent's document: the Node principal
    // does not see it under ACP, so each held Agent reads its own requests.
    let mut staged = Vec::new();
    for agent_identity in agent_identities {
        let rendered = {
            use gents_protocol::document_query::{
                fields::agent_request as fields, Filter, Query, Selection,
            };
            Query::select(
                Selection::doc_id()
                    .field(fields::REQUEST_ID)
                    .field(fields::NODE_DID)
                    .field(fields::AGENT_DID)
                    .field(fields::WORKSPACE_ID)
                    .field(fields::WORKSPACE_OWNER_NODE_DID)
                    .field(fields::WORKSPACE_AUTHORITY)
                    .field(fields::WORKSPACE_SEAL_HASH),
            )
            .filter(Filter::eq(
                fields::LIFECYCLE_STATE,
                RequestLifecycleState::WorkspaceBindingPending.as_str(),
            ))
            .filter(Filter::eq(fields::NODE_DID, node_did))
            .filter(Filter::eq(fields::AGENT_DID, agent_identity.did()))
            .render()
        };
        let access = gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(agent_identity.did())?,
        );
        let response = own_requests(&access, &rendered)
            .await
            .context("load workspace-binding-pending AgentRequest rows as their Agent")?;
        staged.extend(rows::<AgentRequestRow>(
            &defra_node::QueryResponse::success(response["data"].clone()),
            "AgentRequest",
        )?);
    }
    let mut recovered = 0;
    for request in staged {
        let request_doc_id = request
            .doc_id
            .as_deref()
            .context("workspace-binding-pending AgentRequest is missing _docID")?;
        let agent_did = request
            .agent_did
            .as_deref()
            .context("workspace-binding-pending AgentRequest is missing agent_did")?;
        let Some(agent_identity) = agent_identities
            .iter()
            .find(|identity| identity.did() == agent_did)
        else {
            tracing::warn!(
                request_doc_id,
                agent_did,
                "workspace binding recovery requires the selected held Agent"
            );
            continue;
        };
        let lineage = WorkspaceLineage {
            workspace_owner_node_did: Some(request.workspace_owner_node_did.clone().context(
                "workspace-binding-pending AgentRequest is missing workspace_owner_node_did",
            )?),
            workspace_id: Some(
                request
                    .workspace_id
                    .clone()
                    .context("workspace-binding-pending AgentRequest is missing workspace_id")?,
            ),
            workspace_authority: Some(request.workspace_authority.clone().context(
                "workspace-binding-pending AgentRequest is missing workspace_authority",
            )?),
            workspace_seal_hash: request.workspace_seal_hash.clone(),
        };
        match gents_session::workspace::materialize_workspace_binding(
            node,
            &request.request_id,
            request_doc_id,
            agent_identity.as_ref(),
            &lineage,
        )
        .await
        {
            Ok(()) => {
                gents_session::request::lifecycle::materialize::activate_workspace_bound_request_with_identity(
                    node, request_doc_id, identity::Did::new(agent_did)?,
                    Some(agent_identity.as_ref()),
                )
                .await?;
                recovered += 1;
            }
            Err(error) => tracing::warn!(
                request_id = %request.request_id,
                request_doc_id = %request_doc_id,
                %error,
                "workspace binding recovery remains pending"
            ),
        }
    }
    Ok(recovered)
}

pub fn execution_origin_for_trigger_kind(trigger_kind: TriggerKind) -> ExecutionOrigin {
    match trigger_kind {
        TriggerKind::Manual => ExecutionOrigin::Interactive,
        TriggerKind::Schedule | TriggerKind::Event => ExecutionOrigin::Scheduled,
    }
}

const EXPIRED_CLAIM_GRACE_SECS: i64 = 60;

fn row_gates_serial_fire(row: &AgentRequestRow, now: chrono::DateTime<chrono::Utc>) -> bool {
    let state = row.lifecycle_state;
    if !matches!(
        state,
        Some(RequestLifecycleState::Claimed | RequestLifecycleState::Processing)
    ) {
        return true;
    }
    let Some(deadline) = row
        .deadline
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return true;
    };
    match chrono::DateTime::parse_from_rfc3339(deadline) {
        Ok(deadline) => {
            let expired_at = deadline.with_timezone(&chrono::Utc)
                + chrono::Duration::seconds(EXPIRED_CLAIM_GRACE_SECS);
            now <= expired_at
        }
        Err(_) => true,
    }
}

impl MaterializerHandle for ProductionMaterializer {
    fn materialize(
        &self,
        fire: FireMaterialization<'_>,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<String, MaterializeError>> + Send + '_>>
    {
        let FireMaterialization {
            task,
            trigger_id,
            trigger_kind,
            trigger_doc_id,
            source_doc_id,
            correlation,
            trigger_context,
            rendered_prompt,
            rendered_goal_objective,
            durable_fire_key,
            delivery,
            prepared_ids,
        } = fire;
        if matches!(trigger_kind, TriggerKind::Manual)
            && (trigger_id.is_some() || trigger_doc_id.is_some())
        {
            return Box::pin(async {
                Err(anyhow!("Manual trigger materialization must not carry trigger_id").into())
            });
        }

        let prepared_ids =
            prepared_ids.map(|(request, session)| (request.to_owned(), session.to_owned()));
        let delivery = delivery.cloned();
        let resolved = self.resolve_agent(task);
        let node = self.node.clone();
        let task_id = task.task_id.clone();
        let task_label = task.display_label().to_string();
        let rendered_prompt = rendered_prompt.to_string();
        let rendered_goal_objective = rendered_goal_objective.map(str::to_owned);
        let goal_token_budget = task.goal_token_budget;
        let goal_limits = task.goal_limits();
        let durable_fire_key = durable_fire_key.to_string();
        let scoped_trigger_id = trigger_id.map(str::to_owned);
        let logical_trigger_id = trigger_id.map(|id| {
            gents_protocol::trigger_delivery::split_scoped_automation_key(id)
                .1
                .to_owned()
        });
        let trigger_doc_id = trigger_doc_id.map(str::to_owned);
        let source_doc_id = source_doc_id.map(str::to_owned);
        let correlation = correlation.map(str::to_owned);
        let trigger_context = trigger_context.map(str::to_owned);
        let trigger_kind_str = trigger_kind.as_str().to_owned();

        let execution_origin = execution_origin_for_trigger_kind(trigger_kind);

        let outcome = async move {
            let (agent_did, node_did, _deadline_secs, _backend_id, agent_identity) = resolved?;
            let agent_actor = identity::Did::new(agent_did.clone())?;
            gents_session::request::lifecycle::TriggerExecutionContext::parse(
                trigger_context.as_deref(),
            )?;
            let explicit = WorkspaceLineage::from_trigger_context(trigger_context.as_deref())?;
            let mut workspace = explicit;
            gents_session::workspace::stamp_workspace_lineage(
                &node,
                agent_identity.as_ref(),
                &node_did,
                &mut workspace,
            )
            .await?;
            workspace.require_authority_if_workspace_id()?;
            let lineage = TriggerLineage {
                trigger_id: logical_trigger_id.clone(),
                trigger_kind: Some(trigger_kind_str),
                source_doc_id,
                correlation,
                trigger_context,
            };
            let workspace_ref = workspace.is_bound().then_some(&workspace);
            let mut duplicate = false;
            let (enqueued, conversation_title) = if let Some(prepared) = &delivery {
                let mut prepared = prepared.clone();
                if prepared.receipt.goal_id.is_some() {
                    // Task Goals are Agent-owned; select the assignment as the
                    // Agent that validates it inside the delivery transaction.
                    let session_id = prepared.receipt.session_id.clone();
                    let current = gents_store::config_client::ConfigAccess::local_managed_agent(
                        node.clone(),
                        agent_actor.clone(),
                        agent_identity.as_ref(),
                    )?
                    .transact_readonly("trigger.task_goal_assignment", |txn| {
                        let (node_did, session_id) = (&node_did, &session_id);
                        Box::pin(async move {
                            gents_observe::goal::load_canonical_goal_in_txn(
                                txn, node_did, session_id,
                            )
                            .await
                        })
                    })
                    .await?;
                    prepared.receipt.goal_id = Some(gents_observe::goal::task_assignment_goal_id(
                        current.as_ref().map(|goal| goal.goal_id.as_str()),
                        &node_did,
                        &prepared.receipt.session_id,
                    ));
                }
                let fire = &prepared.receipt;
                let title = task_label;
                // Written under the requester that owns the session
                // (Lean `Enrollment.runtimeRequesterScope`).
                let session_scope = if prepared.target_existing
                    && matches!(trigger_kind, TriggerKind::Event | TriggerKind::Schedule)
                {
                    gents_session::session::load_session_requester_scope(
                        &node,
                        &node_did,
                        &fire.session_id,
                        &agent_did,
                    )
                    .await?
                } else {
                    None
                };
                let retry_key = if super::event_delivery::is_group_fire_key(&durable_fire_key) {
                    &durable_fire_key
                } else {
                    &fire.fire_key
                };
                let mut spec =
                    gents_session::request::lifecycle::materialize::pending_agent_request_spec(
                        gents_session::request::lifecycle::materialize::PendingAgentRequest {
                            node_did: &node_did,
                            agent_did: &agent_did,
                            content: &rendered_prompt,
                            execution_origin,
                            trigger_lineage: lineage,
                            conversation_title: Some(&title),
                            workspace_lineage: workspace_ref,
                            requester_did: session_scope.as_deref(),
                            trigger_doc_id: trigger_doc_id.as_deref(),
                        },
                        &fire.request_id,
                        &fire.session_id,
                        Some(retry_key),
                    )?;
                spec.input.goal_assignment = fire.goal_id.as_ref().map(|goal_id| {
                    gents_protocol::request_input::GoalAssignmentInput {
                        goal_id: goal_id.clone(),
                        root_request_doc_id: None,
                    }
                });
                let create = gents_session::request::lifecycle::materialize::build_request(spec)?;
                let admission =
                    match gents_observe::triggers::engine::durable::admit_trigger_delivery(
                        &node,
                        agent_actor,
                        &prepared,
                        &create,
                        Some(agent_identity.as_ref()),
                    )
                    .await?
                    {
                        Ok(admission) => admission,
                        Err(stop) => return Ok(Err(stop.into())),
                    };
                duplicate = admission.duplicate;
                (admission.request, title)
            } else if let Some(objective) = rendered_goal_objective.as_deref() {
                let identity = gents_observe::goal::task_goal_fire_identity(
                    &node_did,
                    &task_id,
                    &durable_fire_key,
                );
                let conversation_title = task_label;
                let mut spec =
                    gents_session::request::lifecycle::materialize::pending_agent_request_spec(
                        gents_session::request::lifecycle::materialize::PendingAgentRequest {
                            node_did: &node_did,
                            agent_did: &agent_did,
                            content: &rendered_prompt,
                            execution_origin,
                            trigger_lineage: lineage,
                            conversation_title: Some(&conversation_title),
                            workspace_lineage: workspace_ref,
                            requester_did: None,
                            trigger_doc_id: trigger_doc_id.as_deref(),
                        },
                        &identity.request_id,
                        &identity.session_id,
                        Some(&identity.retry_key),
                    )?;
                spec.input.goal_assignment =
                    Some(gents_protocol::request_input::GoalAssignmentInput {
                        goal_id: gents_protocol::goal::deterministic_goal_id(
                            &node_did,
                            &identity.session_id,
                        ),
                        root_request_doc_id: None,
                    });
                let create = gents_session::request::lifecycle::build_signed_request(
                    spec,
                    gents_session::request::lifecycle::RequestSigner::Identity(
                        agent_identity.as_ref(),
                    ),
                )
                .await?;
                let enqueued = gents_observe::goal::submit_goal_backed_request_with_identity(
                    &node,
                    agent_actor,
                    gents_observe::operations::goal::GoalStart {
                        node_did: &node_did,
                        session_id: &identity.session_id,
                        objective,
                        token_budget: goal_token_budget,
                        limits: goal_limits,
                    },
                    &create,
                    Some(agent_identity.as_ref()),
                )
                .await?;
                (enqueued, conversation_title)
            } else {
                anyhow::ensure!(
                    goal_token_budget.is_none(),
                    "goal token budget requires a goal objective template"
                );
                anyhow::ensure!(
                    goal_limits == gents_protocol::goal::GoalLimits::default(),
                    "goal limits require a goal objective template"
                );
                let occurrence = match (trigger_kind, scoped_trigger_id.as_deref()) {
                    (TriggerKind::Schedule, Some(trigger_id)) => {
                        Some(gents_protocol::trigger_delivery::FireIdentity::schedule(
                            &node_did,
                            trigger_id,
                            &durable_fire_key,
                        ))
                    }
                    _ => None,
                };
                let (request_id, session_id) = match (&occurrence, &prepared_ids) {
                    (Some(occurrence), _) => {
                        (occurrence.request_id(), Some(occurrence.session_id()))
                    }
                    (None, Some((request, session))) => (request.clone(), Some(session.clone())),
                    (None, None) => (
                        if super::event_delivery::is_group_fire_key(&durable_fire_key) {
                            durable_fire_key.clone()
                        } else {
                            uuid::Uuid::new_v4().to_string()
                        },
                        None,
                    ),
                };
                let retry_key = occurrence.as_ref().map(|occurrence| occurrence.fire_key());
                let conversation_title = task_label;
                let written =
                    gents_session::request::lifecycle::materialize::write_pending_agent_request_with_identity(
                        &node,
                        agent_actor,
                        gents_session::request::lifecycle::materialize::PendingAgentRequest {
                            node_did: &node_did,
                            agent_did: &agent_did,
                            content: &rendered_prompt,
                            execution_origin,
                            trigger_lineage: lineage,
                            conversation_title: Some(&conversation_title),
                            workspace_lineage: workspace_ref,
                            requester_did: None,
                            trigger_doc_id: trigger_doc_id.as_deref(),
                        },
                        gents_session::request::lifecycle::materialize::PendingRequestIdentity {
                            request_id: Some(&request_id),
                            session_id: session_id.as_deref(),
                            retry_key: retry_key.as_deref(),
                        },
                        Some(agent_identity.as_ref()),
                    )
                    .await?;
                duplicate = written.replayed;
                let enqueued = written.request;
                (enqueued, conversation_title)
            };
            if workspace_ref.is_some() {
                gents_session::workspace::materialize_workspace_binding(
                    &node,
                    &enqueued.request_id,
                    &enqueued.doc_id,
                    agent_identity.as_ref(),
                    &workspace,
                )
                .await?;
                gents_session::request::lifecycle::materialize::activate_workspace_bound_request_with_identity(
                    &node,
                    &enqueued.doc_id,
                    identity::Did::new(agent_did.clone())?,
                    Some(agent_identity.as_ref()),
                )
                .await?;
            }
            tracing::info!(
                task_id = %task_id,
                trigger_id = ?logical_trigger_id,
                request_id = %enqueued.request_id,
                session_id = %enqueued.session_id,
                conversation_title = %conversation_title,
                "enqueued AgentRequest for trigger fire"
            );
            Ok::<_, anyhow::Error>(if duplicate {
                Err(MaterializeError::Duplicate(super::MaterializeDuplicate {
                    request_id: enqueued.request_id,
                }))
            } else {
                Ok(enqueued.request_id)
            })
        };
        Box::pin(async move { outcome.await? })
    }

    fn has_active_runtime_request_for_trigger(
        &self,
        node_did: &str,
        trigger_id: &str,
        excluded_request_id: Option<&str>,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        let access = self.trigger_access(trigger_id);
        let (_, logical_trigger_id) =
            gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
        let escaped_node_did = escape_graphql_string(node_did);
        let escaped_trigger_id = escape_graphql_string(logical_trigger_id);
        let request_exclusion_filter = excluded_request_id
            .map(escape_graphql_string)
            .map(|value| format!(r#", request_id: {{ _neq: "{value}" }}"#))
            .unwrap_or_default();
        let active_runtime_states = RequestLifecycleState::active_runtime_graphql_list();
        Box::pin(async move {
            let access = access?;
            let agent_filter = access
                .actor_did()
                .map(|actor| {
                    format!(
                        r#", agent_did: {{ _eq: "{}" }}"#,
                        escape_graphql_string(&actor)
                    )
                })
                .unwrap_or_default();
            // The DID and agent scope are load-bearing: the store also holds
            // other agents' and tenants' requests for the same logical trigger
            // id. Rows are fetched (not existence-checked) because a
            // claimed/processing row past its persisted deadline must not gate;
            // expiry is evaluated here, not via lexicographic RFC3339 in the
            // filter, and the result is never capped (a pile-up of expired rows
            // must not hide a later live row and let Serial double-fire).
            let query = format!(
                r#"query {{
                    AgentRequest(
                        filter: {{
                            node_did: {{ _eq: "{node_did}" }}{agent_filter},
                            caused_by_trigger_id: {{ _eq: "{trigger_id}" }}{request_exclusion_filter},
                            lifecycle_state: {{ _in: {active_runtime_states} }}
                        }}
                    ) {{ _docID request_id lifecycle_state deadline }}
                }}"#,
                node_did = escaped_node_did,
                agent_filter = agent_filter,
                trigger_id = escaped_trigger_id,
                request_exclusion_filter = request_exclusion_filter,
            );
            let response = access
                .transact_readonly("trigger.active_requests", |txn| {
                    let query = &query;
                    Box::pin(async move {
                        let mut response = txn.execute(query).await?;
                        txn.retain_rows_owned_by_actor(&mut response, "AgentRequest")
                            .await?;
                        Ok::<_, anyhow::Error>(response)
                    })
                })
                .await?;
            let resp = serde_json::from_value(response)?;
            let now = chrono::Utc::now();
            let rows = rows::<AgentRequestRow>(&resp, "AgentRequest")?;
            let found = rows.iter().any(|row| row_gates_serial_fire(row, now));
            Ok(found)
        })
    }

    fn supersede_active_runtime_requests_for_trigger(
        &self,
        node_did: &str,
        trigger_id: &str,
        excluded_request_id: Option<&str>,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<usize>> + Send + '_>> {
        let access = self.trigger_access(trigger_id);
        let node = self.node.clone();
        let owner = node_did.to_owned();
        let scoped_trigger_id = trigger_id.to_owned();
        let logical_trigger_id =
            gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id)
                .1
                .to_owned();
        let excluded = excluded_request_id.map(str::to_owned);
        Box::pin(async move {
            let access = access?;
            let _trigger_guard =
                gents_documents::lock_trigger_delivery(&node, &owner, &scoped_trigger_id).await;
            access
                .transact_write("trigger.supersede_requests", |txn| {
                    let owner = &owner;
                    let trigger_id = &logical_trigger_id;
                    let excluded = excluded.as_deref();
                    Box::pin(async move {
                        gents_observe::triggers::engine::durable::supersede_trigger_requests_in_txn(
                            txn, owner, trigger_id, excluded,
                        )
                        .await
                    })
                })
                .await
        })
    }

    fn recover_admitted_fire(
        &self,
        identity: &gents_protocol::trigger_delivery::FireIdentity,
        task: &ResolvedTask,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Option<String>>> + Send + '_>> {
        let identity = identity.clone();
        let access = Self::agent_access(&self.node, &self.snapshot_rx.borrow(), &task.agent_did);
        Box::pin(async move {
            let key = gents_observe::triggers::engine::durable::fire_key(&identity);
            access?
                .transact_readonly("trigger.recover_admitted_fire", |txn| {
                    let key = key.clone();
                    let identity = identity.clone();
                    Box::pin(async move {
                        let rendered = {
                            use gents_protocol::document_query::{
                                fields::trigger_fire as fire, Filter, Query, Selection,
                            };
                            Query::select(Selection::doc_id().field(fire::REQUEST_ID))
                                .filter(Filter::eq(fire::FIRE_KEY, &key))
                                .render()
                        };
                        let mut result = txn.run(&rendered).await?;
                        txn.retain_rows_owned_by_actor(&mut result, "TriggerFire")
                            .await?;
                        let receipts = result["data"]["TriggerFire"]
                            .as_array()
                            .context("fire recovery omitted receipt rows")?;
                        anyhow::ensure!(receipts.len() <= 1, "fire receipt is not unique");
                        let Some(receipt) = receipts.first() else {
                            return Ok(None);
                        };
                        let request_id = identity.request_id();
                        anyhow::ensure!(
                            receipt["request_id"].as_str() == Some(request_id.as_str()),
                            "fire receipt request identity mismatch"
                        );
                        let rendered = {
                            use gents_protocol::document_query::{
                                fields::agent_request as request, Filter, Query, Selection,
                            };
                            Query::select(Selection::doc_id())
                                .filter(Filter::eq(request::NODE_DID, &identity.owner_did))
                                .filter(Filter::eq(request::REQUEST_ID, &request_id))
                                .render()
                        };
                        let mut result = txn.run(&rendered).await?;
                        txn.retain_rows_owned_by_actor(&mut result, "AgentRequest")
                            .await?;
                        anyhow::ensure!(
                            result["data"]["AgentRequest"]
                                .as_array()
                                .is_some_and(|rows| rows.len() == 1),
                            "fire receipt has no unique admitted request"
                        );
                        Ok(Some(request_id))
                    })
                })
                .await
        })
    }

    fn recover_goal_task_fire(
        &self,
        task: &ResolvedTask,
        durable_fire_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Option<String>>> + Send + '_>> {
        let node = self.node.clone();
        let resolved = self.resolve_agent(task);
        let task_id = task.task_id.clone();
        let durable_fire_key = durable_fire_key.to_string();
        Box::pin(async move {
            let (agent_did, node_did, _, _, agent_identity) = resolved?;
            let identity = gents_observe::goal::task_goal_fire_identity(
                &node_did,
                &task_id,
                &durable_fire_key,
            );
            let expected = gents_observe::goal::TaskGoalRequestBinding {
                node_did: node_did.clone(),
                agent_did: agent_did.clone(),
                session_id: identity.session_id,
                request_id: identity.request_id,
                retry_key: identity.retry_key,
            };
            let rendered = {
                use gents_protocol::document_query::{
                    fields::agent_request as fields, Filter, Query, Selection,
                };
                Query::select(
                    Selection::doc_id()
                        .field(fields::REQUEST_ID)
                        .field(fields::NODE_DID)
                        .field(fields::AGENT_DID)
                        .field(fields::SESSION_ID)
                        .field(fields::RETRY_KEY),
                )
                .filter(Filter::eq(fields::REQUEST_ID, &expected.request_id))
                .render()
            };
            let access = gents_store::config_client::ConfigAccess::local_managed_agent(
                node,
                identity::Did::new(&agent_did)?,
                agent_identity.as_ref(),
            )?;
            let response = own_requests(&access, &rendered).await?;
            let requests = response["data"]["AgentRequest"]
                .as_array()
                .context("deterministic Goal Task recovery omitted request rows")?
                .clone();
            anyhow::ensure!(
                requests.len() <= 1,
                "deterministic goal Task request id is not unique"
            );
            let observed = requests
                .first()
                .cloned()
                .map(serde_json::from_value::<gents_observe::goal::TaskGoalRequestBinding>)
                .transpose()
                .context("decoding deterministic goal Task request binding")?;
            let decision =
                gents_observe::goal::decide_task_goal_fire_recovery(&expected, observed.as_ref());
            match decision.disposition {
                gents_observe::goal::TaskGoalFireRecoveryDisposition::Absent => Ok(None),
                gents_observe::goal::TaskGoalFireRecoveryDisposition::Recovered => {
                    Ok(decision.recovered_request_id)
                }
                gents_observe::goal::TaskGoalFireRecoveryDisposition::Conflict => {
                    anyhow::bail!(
                        "deterministic goal Task request identity conflicts with another binding"
                    )
                }
            }
        })
    }

    fn has_materialized_group_request(
        &self,
        node_did: &str,
        trigger_id: &str,
        durable_fire_key: &str,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + '_>> {
        let access = self.trigger_access(trigger_id);
        let owner = node_did.to_string();
        let node_did = node_did.to_owned();
        let logical_trigger_id =
            gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id)
                .1
                .to_owned();
        let durable_fire_key = durable_fire_key.to_owned();
        Box::pin(async move {
            let access = access?;
            let rendered = {
                use gents_protocol::document_query::{
                    fields::agent_request as fields, Filter, Query, Selection,
                };
                let mut query = Query::select(
                    Selection::doc_id()
                        .field(fields::REQUEST_ID)
                        .field(fields::RETRY_KEY),
                )
                .filter(Filter::eq(fields::NODE_DID, &node_did))
                .filter(Filter::eq(
                    fields::CAUSED_BY_TRIGGER_ID,
                    &logical_trigger_id,
                ));
                if let Some(actor) = access.actor_did() {
                    query = query.filter(Filter::eq(fields::AGENT_DID, actor));
                }
                query.render()
            };
            let response = own_requests(&access, &rendered).await?;
            let rows = response["data"]["AgentRequest"]
                .as_array()
                .context("materialized event-trigger group omitted rows")?;
            Ok(rows.iter().any(|row| {
                row["retry_key"].as_str() == Some(durable_fire_key.as_str())
                    || row
                        .get("request_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|request_id| {
                            super::event_delivery::request_matches_fire_key(
                                &owner,
                                request_id,
                                &durable_fire_key,
                            )
                        })
            }))
        })
    }
}
