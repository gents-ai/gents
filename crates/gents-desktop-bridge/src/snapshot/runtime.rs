#[cfg(test)]
use gents_observe::client_inference::backend_config_view;

use crate::client_runtime::ClientRuntime;
use gents_documents::{BashMode, FileToolMode};
use gents_protocol::row::{
    AgentReadinessUnavailableReason, AgentReadinessUnknownReason, NodeReadinessRow,
    ProjectedAgentReadiness,
};

use super::super::types::{
    normalize_optional, AgentContext, AgentEnvironmentView, AgentReadinessStatusView,
    AgentReadinessUnknownReasonView, AgentUnavailableReasonView, AgentView, DeploymentView,
    DesktopRuntimeSnapshot, InferenceProfile, MailboxItemView, NodeReadinessSourceView,
    NodeReadinessView, QuestionView, RuntimeView, SessionSummary, SkillView, TaskRecentRunsView,
    TaskRunSummaryView, TaskView, Tools, TriggerView,
};
use super::runtime_tasks::{recent_runs_for_task_views, session_summaries, task_run_histories};

pub(crate) fn node_reads(
    core: &ClientRuntime,
    node_did: &str,
) -> anyhow::Result<gents_store::config_client::ConfigAccess> {
    core.operator_observation_graphql(node_did)
        .map(gents_store::config_client::ConfigAccess::Graphql)
        .ok_or_else(|| anyhow::anyhow!("Runtime {node_did} has no authenticated GraphQL endpoint"))
}

/// The questions put to this reader that do not parse, by node and document,
/// with the hash of the payload each was last warned about. A snapshot leaves
/// such a question out and warns once for each payload, not on every build.
#[derive(Default)]
pub(crate) struct UnreadableQuestions(
    std::sync::Mutex<rapidhash::RapidHashMap<(String, String), String>>,
);

impl UnreadableQuestions {
    /// Warns about each of `node_did`'s `unreadable` questions whose payload
    /// it has not warned about, and forgets the node's questions that are no
    /// longer among them. Returns how many it warned about.
    pub(crate) fn note(
        &self,
        node_did: &str,
        unreadable: &[(
            &gents_protocol::row::QuestionRow,
            gents_protocol::question::QuestionError,
        )],
    ) -> usize {
        let mut warned = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut new = 0;
        for (row, error) in unreadable {
            let hash = gents_session::session::question::question_hash(&row.question);
            let key = (node_did.to_owned(), row.doc_id.clone());
            if warned.insert(key, hash.clone()).as_ref() == Some(&hash) {
                continue;
            }
            new += 1;
            tracing::warn!(
                question = %row.doc_id,
                node = %node_did,
                %error,
                "a question put to this reader does not parse, so the desktop does not \
                 show it; update this app if its node runs a newer Gents, otherwise the \
                 stored question is damaged: report it with its id"
            );
        }
        warned.retain(|(node, doc_id), _| {
            node != node_did || unreadable.iter().any(|(row, _)| row.doc_id == *doc_id)
        });
        new
    }
}

/// One `DeploymentView` per configured node, each built only from that node's
/// own store; the fleet totals sum the nodes' stores.
pub async fn build_runtime_snapshot(core: &ClientRuntime) -> DesktopRuntimeSnapshot {
    let stores = core.stores();
    let mut row_count = 0;
    let mut approx_serialized_bytes = 0_usize;
    let mut operator_config_authoritative_node_dids = Vec::new();
    let mut deployments = core
        .runtime_connections()
        .into_iter()
        .map(|peer| {
            let store = stores.snapshot(&peer.node_did);
            row_count += store.row_count();
            approx_serialized_bytes =
                approx_serialized_bytes.saturating_add(store.approx_serialized_bytes());
            operator_config_authoritative_node_dids.extend(
                store
                    .operator_config_authoritative_node_dids
                    .iter()
                    .filter(|did| **did == peer.node_did)
                    .cloned(),
            );
            let node_row = store.nodes.iter().find(|row| row.node_did == peer.node_did);
            let mailbox_items = store
                .mailbox_items
                .iter()
                .filter(|row| {
                    row.node_did == peer.node_did
                        && gents_session::operations::mailbox::serves_stored(
                            gents_protocol::operations::mailbox::MailboxListScope::Waiting,
                            &row.status,
                        )
                })
                .map(MailboxItemView::from)
                .collect::<Vec<_>>();
            let mut unreadable = Vec::new();
            let questions = store
                .questions
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .filter_map(
                    |row| match QuestionView::from_row(row, &store.question_answers) {
                        Ok(view) => Some(view),
                        Err(error) => {
                            unreadable.push((row, error));
                            None
                        }
                    },
                )
                .collect::<Vec<_>>();
            core.unreadable_questions()
                .note(&peer.node_did, &unreadable);
            let inference = gents_observe::client_inference::InferenceSetupState::project(
                &store,
                &peer.node_did,
            );
            let node = inference.node;
            let node_config = node_row.cloned();
            let agent_configs = inference.agent_configs;
            let default_agent_did = store
                .default_agent_did_for_node(&peer.node_did)
                .map(str::to_owned);
            let runtime = store.latest_runtime(&peer.node_did).map(|row| RuntimeView {
                reconcile_phase: normalize_optional(row.reconcile_phase.as_deref()),
                last_reconcile_result: normalize_optional(row.last_reconcile_result.as_deref()),
                last_reconcile_error: normalize_optional(row.last_reconcile_error.as_deref()),
                updated_at: normalize_optional(row.updated_at.as_deref()),
                agent_executor_capacity: row.agent_executor_capacity,
                agent_executor_queue_depth: row.agent_executor_queue_depth,
            });

            let agents = inference.agents;
            let agent_dids = agents
                .iter()
                .map(|agent| agent.agent_did.as_str())
                .collect::<Vec<_>>();
            let inference_backends = inference.inference_backends;
            let inference_profiles = inference.inference_profiles;
            let mut inference_sampling = store
                .inference_sampling
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            inference_sampling.sort_by(|left, right| left.sampling_id.cmp(&right.sampling_id));
            let mut inference_execution = store
                .inference_execution
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            inference_execution.sort_by(|left, right| left.execution_id.cmp(&right.execution_id));
            let mut contexts = store
                .contexts
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            contexts.sort_by(|left, right| left.context_id.cmp(&right.context_id));
            let mut compactions = store
                .compactions
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            compactions.sort_by(|left, right| left.compaction_id.cmp(&right.compaction_id));
            let mut tools = store
                .tools
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            tools.sort_by(|left, right| left.tools_id.cmp(&right.tools_id));

            let mut tool_service_registries = store
                .tool_service_registries
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            tool_service_registries.sort_by(|left, right| left.service_id.cmp(&right.service_id));
            let mut agent_targets = store
                .agent_targets
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            agent_targets.sort_by(|left, right| left.target_id.cmp(&right.target_id));
            let mut datastore_tool_surfaces = store
                .datastore_tool_surfaces
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            datastore_tool_surfaces.sort_by(|left, right| left.surface_id.cmp(&right.surface_id));

            let mut skills = store
                .skills
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .map(|row| SkillView {
                    skill_id: row.skill_id.clone(),
                    node_did: Some(row.node_did.clone()),
                    name: normalize_optional(row.name.as_deref()),
                    description: normalize_optional(row.description.as_deref()),
                    instructions: normalize_optional(row.instructions.as_deref()),
                    source_directory: row.source_directory.clone(),
                    tool_refs: row.tool_refs.clone(),
                    display_name: normalize_optional(row.display_name.as_deref()),
                    interface_json: normalize_optional(row.interface_json.as_deref()),
                    enabled: Some(row.enabled),
                    created_at: normalize_optional(row.created_at.as_deref()),
                    tags: row.tags.clone(),
                })
                .collect::<Vec<_>>();
            skills.sort_by(|left, right| left.skill_id.cmp(&right.skill_id));

            let scoped_task_rows = store
                .tasks
                .iter()
                .filter(|row| {
                    row.node_did == peer.node_did && agent_dids.contains(&row.agent_did.as_str())
                })
                .collect::<Vec<_>>();
            let mut schedules = store
                .schedules
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            schedules.sort_by(|left, right| left.schedule_id.cmp(&right.schedule_id));
            let mut event_sources = store
                .event_sources
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .cloned()
                .collect::<Vec<_>>();
            event_sources.sort_by(|left, right| left.event_source_id.cmp(&right.event_source_id));
            let mut triggers = store
                .triggers
                .iter()
                .filter(|row| row.node_did == peer.node_did)
                .map(|row| {
                    let observation = store
                        .trigger_observations
                        .iter()
                        .find(|observation| observation.trigger_id == row.trigger_id);
                    let schedule_observation = store
                        .schedule_observations
                        .iter()
                        .find(|observation| observation.trigger_id == row.trigger_id);
                    TriggerView {
                        config: row.clone(),
                        next_run_at: schedule_observation.and_then(|item| item.next_run_at.clone()),
                        last_attempt_at: observation.and_then(|item| item.last_attempt_at.clone()),
                        last_fired_source_doc_id: observation
                            .and_then(|item| item.last_fired_source_doc_id.clone()),
                        last_status: observation.and_then(|item| item.last_status.clone()),
                        last_error: observation.and_then(|item| item.last_error.clone()),
                        fire_count: observation.and_then(|item| item.fire_count),
                    }
                })
                .collect::<Vec<_>>();
            triggers.sort_by(|left, right| left.config.trigger_id.cmp(&right.config.trigger_id));

            let mut run_histories = task_run_histories(store.as_ref(), &peer.node_did, &triggers);
            let mut tasks = scoped_task_rows
                .into_iter()
                .map(|row| {
                    project_task_view(
                        row,
                        recent_runs_for_task_views(&triggers, &peer.node_did, &row.task_id),
                        run_histories.remove(&row.task_id).unwrap_or_default(),
                    )
                })
                .collect::<Vec<_>>();
            tasks.sort_by(|left, right| left.task_id.cmp(&right.task_id));

            let mut sessions = session_summaries(
                &store.sessions,
                &store.requests,
                &peer.node_did,
                &tasks,
                &triggers,
            );
            for summary in &mut sessions {
                summary.unreadable_reason = core
                    .session_unreadable_reason(&summary.node_did)
                    .map(str::to_owned);
                summary.unsendable_reason = summary.unreadable_reason.clone();
            }

            let operator_root = peer
                .local_node_home
                .as_deref()
                .map(std::path::Path::new)
                .and_then(super::resolve_node_home_tool_root);
            let agent_environments = resolve_agent_environments(
                &agents,
                &inference_profiles,
                &contexts,
                &tools,
                &skills,
                &sessions,
                operator_root.as_deref(),
            );

            let runtime_connection = stores
                .runtime_connection(&peer.node_did)
                .map(|status| status.as_str().to_owned());
            let chat_refusal = peer.refusal(&peer.node_did);
            let chat_safe = chat_refusal.is_none();
            let operator_access = peer.validate();
            let node_readiness = project_node_readiness(
                store.node_readiness(&peer.node_did),
                &peer.node_did,
                agents.iter().map(|agent| agent.agent_did.as_str()),
                default_agent_did.as_deref(),
            );

            DeploymentView {
                local: peer.local_node_home.is_some(),
                label: peer.label,
                node_did: peer.node_did,
                graphql: Some(peer.graphql),
                runtime_connection,
                chat_safe,
                chat_refusal: chat_refusal.map(Into::into),
                operator_access,
                node,
                node_config,
                agent_configs,
                runtime,
                node_readiness,
                agents,
                agent_environments,
                inference_backends,
                inference_profiles,
                tools,
                contexts,
                compactions,
                inference_sampling,
                inference_execution,
                tool_service_registries,
                agent_targets,
                datastore_tool_surfaces,
                skills,
                tasks,
                schedules,
                event_sources,
                triggers,
                sessions,
                mailbox_items,
                questions,
            }
        })
        .collect::<Vec<_>>();

    futures::future::join_all(deployments.iter_mut().map(|deployment| async move {
        if let Ok(access) = node_reads(core, &deployment.node_did) {
            super::runtime_tasks::resolve_summary_starters(
                &access,
                core.starters(),
                deployment.sessions.iter_mut(),
            )
            .await;
        }
        super::runtime_tasks::apply_originating_tasks(
            &mut deployment.sessions,
            &deployment.tasks,
            &deployment.node_did,
        );
    }))
    .await;
    super::runtime_tasks::apply_scoped_originating_tasks(&mut deployments);
    deployments.sort_by(|left, right| left.label.cmp(&right.label));

    DesktopRuntimeSnapshot {
        client_did: core.node_identity().did().to_owned(),
        sync_health: super::project_client_sync_health(core),
        access_requests: core
            .runtime_connections()
            .into_iter()
            .filter_map(|connection| {
                let request = connection.access_request?;
                Some(
                    gents_protocol::client_access::ClientAccessReceipt {
                        request_id: request.request_id,
                        node_did: connection.node_did,
                        client_did: request.client_did,
                        state: connection
                            .access_state
                            .unwrap_or(gents_protocol::client_access::ClientAccessState::Pending),
                    }
                    .into(),
                )
            })
            .collect(),
        row_count,
        approx_serialized_bytes,
        operator_config_authoritative_node_dids: {
            operator_config_authoritative_node_dids.sort();
            (!operator_config_authoritative_node_dids.is_empty())
                .then_some(operator_config_authoritative_node_dids)
        },
        deployments,
        unkept_changes: core.owed.unkept(),
    }
}

fn project_task_view(
    task: &gents_documents::Task,
    recent_runs: TaskRecentRunsView,
    run_history: Vec<TaskRunSummaryView>,
) -> TaskView {
    TaskView {
        emit_outcome: task.emit_outcome,
        task_id: task.task_id.clone(),
        name: normalize_optional(task.display_name.as_deref()),
        description: normalize_optional(task.description.as_deref()),
        agent_did: Some(task.agent_did.clone()),
        prompt_template: Some(task.prompt_template.clone()),
        goal_objective_template: normalize_optional(task.goal_objective_template.as_deref()),
        goal_token_budget: task.goal_token_budget,
        goal_max_infrastructure_retries: task.goal_max_infrastructure_retries,
        hooks: task.hooks.clone(),
        enabled: Some(task.enabled),
        output_schema_ref: task.output_schema_ref.clone(),
        tags: task.tags.clone(),
        recent_runs,
        run_history,
    }
}

#[cfg(test)]
mod task_view_tests {
    use super::*;

    #[test]
    fn canonical_task_hooks_and_tags_survive_projection() {
        let task : gents_documents::Task = serde_json :: from_value (serde_json :: json ! ({ "node_did" : "did:test:owner" , "task_id" : "release" , "display_name" : "Release" , "agent_did" : "operator" , "prompt_template" : "Ship it" , "emit_outcome" : true , "output_schema_ref" : "schemas/release-result.json" , "hooks" : [{ "hook_id" : "prepare" , "phase" : "before" , "command" : ["sh" , "-c" , "./prepare.sh"] , "timeout_secs" : 45 } , { "hook_id" : "cleanup" , "phase" : "finally" , "command" : ["./cleanup"] }] , "tags" : ["release" , "operator"] })) . expect ("canonical task") ;
        let view = project_task_view(
            &task,
            TaskRecentRunsView {
                total_fires: 0,
                last_attempt_at: None,
                last_status: None,
                last_error: None,
                schedule_count: 0,
                event_count: 0,
            },
            Vec::new(),
        );
        assert_eq!(view.hooks, task.hooks);
        assert!(view.emit_outcome);
        assert_eq!(view.output_schema_ref, task.output_schema_ref);
        assert_eq!(view.tags, ["release", "operator"]);
        let wire = serde_json::to_value(view).expect("TaskView wire value");
        assert_eq!(wire["hooks"][0]["hook_id"], "prepare");
        assert_eq!(wire["hooks"][0]["phase"], "before");
        assert_eq!(wire["hooks"][0]["timeout_secs"], 45);
        assert_eq!(wire["hooks"][1]["phase"], "finally");
        assert_eq!(wire["tags"], serde_json::json!(["release", "operator"]));
    }
}

pub(crate) fn project_node_readiness<'a>(
    row: Option<&NodeReadinessRow>,
    expected_node_did: &str,
    configured_agent_dids: impl IntoIterator<Item = &'a str>,
    configured_default_agent_did: Option<&str>,
) -> NodeReadinessView {
    let projection = gents_protocol::row::project_node_readiness(
        row,
        expected_node_did,
        configured_agent_dids,
        configured_default_agent_did,
    );
    NodeReadinessView {
        source: match projection.unknown_reason {
            Some(reason) => NodeReadinessSourceView::Unknown {
                reason: reason.into(),
            },
            None => NodeReadinessSourceView::Current,
        },
        active_generation: projection.active_generation,
        router_generation: projection.router_generation,
        updated_at: normalize_optional(projection.updated_at.as_deref()),
        agents: projection
            .agents
            .into_iter()
            .map(|(agent_did, state)| match state {
                ProjectedAgentReadiness::Ready => AgentReadinessStatusView::Ready { agent_did },
                ProjectedAgentReadiness::Unavailable(reason) => {
                    AgentReadinessStatusView::Unavailable {
                        agent_did,
                        reason: reason.into(),
                    }
                }
                ProjectedAgentReadiness::Unknown(reason) => AgentReadinessStatusView::Unknown {
                    agent_did,
                    reason: reason.into(),
                },
            })
            .collect(),
    }
}

impl From<AgentReadinessUnavailableReason> for AgentUnavailableReasonView {
    fn from(reason: AgentReadinessUnavailableReason) -> Self {
        match reason {
            AgentReadinessUnavailableReason::AgentDisabled => Self::AgentDisabled,
            AgentReadinessUnavailableReason::RuntimeConfigurationInvalid => {
                Self::RuntimeConfigurationInvalid
            }
            AgentReadinessUnavailableReason::BackendNotConfigured => Self::BackendNotConfigured,
            AgentReadinessUnavailableReason::BackendDisabled => Self::BackendDisabled,
            AgentReadinessUnavailableReason::BackendTemporarilyUnavailable => {
                Self::BackendTemporarilyUnavailable
            }
            AgentReadinessUnavailableReason::CredentialsRequired => Self::CredentialsRequired,
            AgentReadinessUnavailableReason::SubscriptionNotEntitled => {
                Self::SubscriptionNotEntitled
            }
            AgentReadinessUnavailableReason::InferenceProfileInvalid => {
                Self::InferenceProfileInvalid
            }
            AgentReadinessUnavailableReason::ToolConfigurationInvalid => {
                Self::ToolConfigurationInvalid
            }
            AgentReadinessUnavailableReason::ToolSurfaceUnavailable => Self::ToolSurfaceUnavailable,
            AgentReadinessUnavailableReason::WorkspaceRootReaderMissing => {
                Self::WorkspaceRootReaderMissing
            }
            AgentReadinessUnavailableReason::ExecutorStartFailed => Self::ExecutorStartFailed,
        }
    }
}

impl From<AgentReadinessUnknownReason> for AgentReadinessUnknownReasonView {
    fn from(reason: AgentReadinessUnknownReason) -> Self {
        match reason {
            AgentReadinessUnknownReason::ReadinessMissing => Self::ReadinessMissing,
            AgentReadinessUnknownReason::ReadinessMalformed => Self::ReadinessMalformed,
            AgentReadinessUnknownReason::ReadinessVersionUnsupported => {
                Self::ReadinessVersionUnsupported
            }
            AgentReadinessUnknownReason::ProcessNotReady => Self::ProcessNotReady,
            AgentReadinessUnknownReason::RouterGenerationStale => Self::RouterGenerationStale,
            AgentReadinessUnknownReason::AgentNotAssigned => Self::AgentNotAssigned,
            AgentReadinessUnknownReason::StorageUnavailable => Self::StorageUnavailable,
            AgentReadinessUnknownReason::RouterFailed => Self::RouterFailed,
        }
    }
}

fn resolve_agent_environments(
    agents: &[AgentView],
    profiles: &[InferenceProfile],
    contexts: &[AgentContext],
    tools: &[Tools],
    skills: &[SkillView],
    sessions: &[SessionSummary],
    operator_root: Option<&std::path::Path>,
) -> Vec<AgentEnvironmentView> {
    agents
        .iter()
        .map(|agent| {
            let context = agent.context_id.as_deref().and_then(|id| {
                contexts
                    .iter()
                    .find(|context| context.node_did == agent.node_did && context.context_id == id)
            });
            let selected_tools = context
                .and_then(|context| context.tools_id.as_deref())
                .and_then(|id| {
                    tools
                        .iter()
                        .find(|tools| tools.node_did == agent.node_did && tools.tools_id == id)
                });
            let unresolved_tools = (agent.context_id.is_some() && context.is_none())
                || (context.is_some_and(|context| context.tools_id.is_some())
                    && selected_tools.is_none());
            let profile = agent.inference_profile_id.as_deref().and_then(|id| {
                profiles
                    .iter()
                    .find(|profile| profile.node_did == agent.node_did && profile.profile_id == id)
            });
            let matching_sessions = sessions
                .iter()
                .filter(|session| session.agent_did.as_deref() == Some(agent.agent_did.as_str()))
                .collect::<Vec<_>>();
            let skill_names = context
                .into_iter()
                .flat_map(|context| &context.skill_ids)
                .map(|id| {
                    skills
                        .iter()
                        .find(|skill| {
                            skill.node_did.as_deref() == Some(agent.node_did.as_str())
                                && skill.skill_id == *id
                        })
                        .and_then(|skill| skill.display_name.clone().or_else(|| skill.name.clone()))
                        .unwrap_or_else(|| id.clone())
                })
                .collect();
            let host = selected_tools.and_then(|tools| tools.host.as_ref());
            AgentEnvironmentView {
                agent_did: agent.agent_did.clone(),
                display_name: agent.display_name.clone(),
                enabled: agent.enabled,
                is_default: agent.is_default,
                model_name: profile.map(|profile| profile.model_name.clone()),
                reasoning_effort: profile.and_then(|profile| profile.reasoning_effort),
                inference_profile_name: profile
                    .and_then(|profile| profile.display_name.clone())
                    .or_else(|| agent.inference_profile_id.clone()),
                workspace_root: host.and_then(|host| {
                    let stored_root = host
                        .root
                        .as_deref()
                        .map(str::trim)
                        .filter(|root| !root.is_empty())
                        .map(std::path::Path::new);
                    gents_session::surface_root::resolve_effective_tool_root(
                        &agent.agent_did,
                        stored_root,
                        operator_root,
                    )
                    .ok()
                    .flatten()
                    .map(|root| root.to_string_lossy().into_owned())
                }),
                file_access: if unresolved_tools {
                    "unknown"
                } else {
                    file_access_label(selected_tools)
                }
                .into(),
                bash_access: if unresolved_tools {
                    "unknown"
                } else {
                    bash_access_label(selected_tools)
                }
                .into(),
                network_access: host
                    .and_then(|host| host.bash.as_ref())
                    .and_then(|bash| bash.network_mode)
                    .map(|mode| mode.as_str().into()),
                skill_names,
                session_count: matching_sessions.len(),
                active_session_count: matching_sessions
                    .iter()
                    .filter(|row| session_is_active(row))
                    .count(),
            }
        })
        .collect()
}

fn file_access_label(tools: Option<&Tools>) -> &'static str {
    match tools
        .and_then(|tools| tools.host.as_ref())
        .and_then(|host| host.files.as_ref())
        .map(|files| files.mode)
    {
        None | Some(FileToolMode::Off) => "off",
        Some(FileToolMode::ReadOnly) => "read-only",
        Some(FileToolMode::ReadWrite) => "read / write",
    }
}

fn bash_access_label(tools: Option<&Tools>) -> &'static str {
    match tools
        .and_then(|tools| tools.host.as_ref())
        .and_then(|host| host.bash.as_ref())
        .map(|bash| bash.mode)
    {
        None | Some(BashMode::Off) => "off",
        Some(BashMode::ReadOnly) => "read-only",
        Some(BashMode::Unrestricted) => "unrestricted",
    }
}

fn session_is_active(session: &SessionSummary) -> bool {
    let Some(state) = session.turn_state.as_deref() else {
        return false;
    };
    !matches!(
        state.to_ascii_lowercase().as_str(),
        "completed"
            | "failed"
            | "error"
            | "dead"
            | "superseded"
            | "interrupted"
            | "cancelled"
            | "idle"
    )
}

#[cfg(test)]
mod node_readiness_conformance_tests {
    use super::*;

    #[test]
    fn malformed_and_unpaired_observations_fail_closed_with_typed_reasons() {
        let row = NodeReadinessRow {
            node_did: "did:test:bad-readiness".to_string(),
            snapshot_json: "not-json".to_string(),
            updated_at: "2026-08-28T00:00:00Z".to_string(),
        };
        let malformed =
            project_node_readiness(Some(&row), "did:test:node", ["default"], Some("default"));
        assert!(matches!(
            malformed.agents.as_slice(),
            [AgentReadinessStatusView::Unknown {
                reason: AgentReadinessUnknownReasonView::ReadinessMalformed,
                ..
            }]
        ));
        assert!(matches!(
            malformed.source,
            NodeReadinessSourceView::Unknown {
                reason: AgentReadinessUnknownReasonView::ReadinessMalformed
            }
        ));
    }
}

#[cfg(test)]
mod agent_environment_tests {
    use super::*;
    use gents_documents::inference_defaults::ReasoningEffort;

    fn agent() -> AgentView {
        AgentView {
            creation_nonce: "a".repeat(64),
            agent_did: "default".into(),
            node_did: "did:test:owner".into(),
            display_name: "Amy".into(),
            description: None,
            context_id: Some("context".into()),
            inference_profile_id: Some("profile".into()),
            enabled: true,
            is_default: true,
            tags: Vec::new(),
            request_workers: None,
            wait_cap: None,
            created_at: None,
        }
    }
    fn context() -> AgentContext {
        serde_json::from_value(serde_json::json!({"context_id":"context", "node_did":"did:test:owner", "tools_id":"tools", "skill_ids":["diagnostics"]})).unwrap()
    }
    fn profile() -> InferenceProfile {
        serde_json::from_value(serde_json::json!({"profile_id":"profile", "node_did":"did:test:owner", "backend_id":"backend", "model_name":"gpt-test", "display_name":"Long context"})).unwrap()
    }
    fn tools() -> Tools {
        serde_json::from_value(serde_json::json!({"tools_id":"tools", "node_did":"did:test:owner", "host":{"root":"/work/amygdala", "files":{"mode":"ReadWrite"}, "bash":{"mode":"ReadOnly"}}})).unwrap()
    }

    fn skill() -> SkillView {
        SkillView {
            skill_id: "diagnostics".to_string(),
            node_did: Some("did:test:owner".into()),
            name: Some("diagnostics".to_string()),
            description: None,
            instructions: None,
            tool_refs: vec![],
            display_name: Some("Host diagnostics".to_string()),
            interface_json: None,
            source_directory: None,
            enabled: Some(true),
            created_at: None,
            tags: vec![],
        }
    }

    fn session(
        session_id: &str,
        agent_did: Option<&str>,
        turn_state: Option<&str>,
    ) -> SessionSummary {
        SessionSummary {
            started_by: None,
            node_did: "did:test:owner".into(),
            requester_did: None,
            latest_request_doc_id: None,
            closed_at: None,
            archived_at: None,
            archive_revision: "0".into(),
            tags: vec![],
            provenance: None,
            session_id: session_id.to_string(),
            title: None,
            preview_text: None,
            reply_preview: None,
            status: None,
            agent_did: agent_did.map(str::to_string),
            latest_request_id: None,
            task_id: None,
            task_name: None,
            task_origin: None,
            trigger_id: None,
            trigger_kind: None,
            created_at: None,
            updated_at: None,
            turn_state: turn_state.map(str::to_string),
            message_count: None,
            tool_call_count: None,
            unreadable_reason: None,
            unsendable_reason: None,
            cwd: None,
        }
    }

    #[test]
    fn resolves_runnable_environment_once_for_clients() {
        let mut status_only_active = session("status-active", Some("default"), None);
        status_only_active.status = Some("active".to_string());
        let unassigned = session("unassigned", None, Some("processing"));
        let environments = resolve_agent_environments(
            &[agent()],
            &[profile()],
            &[context()],
            &[tools()],
            &[skill()],
            &[
                session("active", Some("default"), Some("processing")),
                session("complete", Some("default"), Some("completed")),
                status_only_active,
                unassigned,
            ],
            None,
        );

        let environment = &environments[0];
        assert_eq!(environment.display_name, "Amy");
        assert_eq!(environment.model_name.as_deref(), Some("gpt-test"));
        assert_eq!(
            environment.inference_profile_name.as_deref(),
            Some("Long context")
        );
        assert_eq!(
            environment.workspace_root.as_deref(),
            Some("/work/amygdala")
        );
        assert_eq!(environment.file_access, "read / write");
        assert_eq!(environment.bash_access, "read-only");
        assert_eq!(environment.skill_names, vec!["Host diagnostics"]);
        assert_eq!(environment.session_count, 3);
        assert_eq!(environment.active_session_count, 1);
    }

    #[test]
    fn environment_carries_the_profile_reasoning_effort_beside_its_model() {
        let mut effortful = profile();
        effortful.reasoning_effort = Some(ReasoningEffort::High);
        let environments = resolve_agent_environments(
            &[agent()],
            &[effortful],
            &[context()],
            &[tools()],
            &[],
            &[],
            None,
        );
        assert_eq!(environments[0].model_name.as_deref(), Some("gpt-test"));
        assert_eq!(
            environments[0].reasoning_effort,
            Some(ReasoningEffort::High)
        );

        let environments = resolve_agent_environments(
            &[agent()],
            &[profile()],
            &[context()],
            &[tools()],
            &[],
            &[],
            None,
        );
        assert_eq!(environments[0].reasoning_effort, None);
    }

    #[test]
    fn environment_workspace_root_projects_the_meet_not_the_stored_grant() {
        let workspace = tempfile::tempdir().expect("workspace");
        let project = workspace.path().join("project");
        std::fs::create_dir_all(&project).expect("narrowed operator root");
        let canonical_project = std::fs::canonicalize(&project).unwrap();
        let canonical_project = canonical_project.to_str().expect("utf-8 root");

        let mut wide = tools();
        wide.host.as_mut().unwrap().root = Some(workspace.path().to_string_lossy().into_owned());
        let environments = resolve_agent_environments(
            &[agent()],
            &[profile()],
            &[context()],
            &[wide],
            &[skill()],
            &[],
            Some(&project),
        );
        assert_eq!(
            environments[0].workspace_root.as_deref(),
            Some(canonical_project),
            "the view must agree with the clamped root the runtime uses"
        );

        let mut rootless = tools();
        rootless.host.as_mut().unwrap().root = None;
        let environments = resolve_agent_environments(
            &[agent()],
            &[profile()],
            &[context()],
            &[rootless],
            &[skill()],
            &[],
            Some(&project),
        );
        assert_eq!(
            environments[0].workspace_root.as_deref(),
            Some(canonical_project),
            "a rootless default inherits the operator root in the view"
        );

        let elsewhere = tempfile::tempdir().expect("elsewhere");
        let mut disjoint = tools();
        disjoint.host.as_mut().unwrap().root =
            Some(elsewhere.path().to_string_lossy().into_owned());
        let environments = resolve_agent_environments(
            &[agent()],
            &[profile()],
            &[context()],
            &[disjoint],
            &[skill()],
            &[],
            Some(&project),
        );
        assert_eq!(
            environments[0].workspace_root, None,
            "a grant the runtime refuses must not appear as authority"
        );
    }

    #[test]
    fn missing_or_foreign_references_do_not_invent_model_or_tool_permissions() {
        let mut foreign_profile = profile();
        foreign_profile.node_did = "did:test:foreign".into();
        let mut foreign_tools = tools();
        foreign_tools.node_did = "did:test:foreign".into();
        let environments = resolve_agent_environments(
            &[agent()],
            &[foreign_profile],
            &[context()],
            &[foreign_tools],
            &[],
            &[],
            None,
        );
        assert_eq!(environments[0].model_name, None);
        assert_eq!(environments[0].file_access, "unknown");
        assert_eq!(environments[0].bash_access, "unknown");
        assert_eq!(environments[0].workspace_root, None);
    }
}

#[cfg(test)]
mod backend_config_view_tests {
    use super::*;

    #[test]
    fn backend_view_never_serializes_key_and_uses_exact_oauth_catalog() {
        let mut backend: gents_documents::InferenceBackend =
            serde_json::from_value(serde_json::json!({
                "node_did":"owner","backend_id":"backend","name":"Backend",
                "provider_kind":"OpenAiCompatible","endpoint":"http://localhost/v1",
                "auth":{"kind":"api_key","key":"NEVER-EXPORT-KEY"}
            }))
            .unwrap();
        let view = backend_config_view(&backend, None);
        assert!(view.api_key_configured);
        assert!(!serde_json::to_string(&view)
            .unwrap()
            .contains("NEVER-EXPORT-KEY"));
        backend.auth = gents_documents::BackendAuth::NodeOAuth { account_ref: None };
        let observation = serde_json::from_value(serde_json::json!({
            "backend_id":"backend","catalogs":[
                {"node_did":"foreign","observed_at":"now","models":[{"model_name":"foreign-model"}]},
                {"node_did":"owner","observed_at":"now","models":[{
                    "model_name":"own-model",
                    "context_window":272000,
                    "max_context_window":872000
                }]}
            ]
        })).unwrap();
        let view = backend_config_view(&backend, Some(&observation));
        assert_eq!(view.account_ref, None);
        assert_eq!(view.models, ["own-model"]);
        assert_eq!(view.advertised_models[0].context_window, Some(272_000));
        assert_eq!(view.advertised_models[0].max_context_window, Some(872_000));
        backend.auth = gents_documents::BackendAuth::NodeOAuth {
            account_ref: Some("acct-2".into()),
        };
        let view = backend_config_view(&backend, Some(&observation));
        assert_eq!(view.account_ref.as_deref(), Some("acct-2"));
    }
}

#[cfg(test)]
mod unreadable_question_tests {
    use super::*;

    fn row(doc_id: &str, payload: &str) -> gents_protocol::row::QuestionRow {
        serde_json::from_value(serde_json::json!({
            "_docID": doc_id, "question_key": "key", "node_did": "did:test:node",
            "asker_did": "did:test:agent", "addressee_did": "did:test:person",
            "status": "open", "title": "Probe", "question": payload,
            "created_at": "2026-12-22T00:00:00Z", "updated_at": "2026-12-22T00:00:00Z"
        }))
        .unwrap()
    }

    fn note(
        seen: &UnreadableQuestions,
        node_did: &str,
        rows: &[gents_protocol::row::QuestionRow],
    ) -> usize {
        let unreadable = rows
            .iter()
            .map(|row| {
                let error = QuestionView::from_row(row, &[]).expect_err("the payload parses");
                (row, error)
            })
            .collect::<Vec<_>>();
        seen.note(node_did, &unreadable)
    }

    #[test]
    fn an_unparseable_question_is_warned_about_once_per_payload() {
        let seen = UnreadableQuestions::default();
        let first = row("question-1", "{\"prompt\": 1}");
        assert_eq!(note(&seen, "node", std::slice::from_ref(&first)), 1);
        assert_eq!(note(&seen, "node", std::slice::from_ref(&first)), 0);
        assert_eq!(note(&seen, "other-node", std::slice::from_ref(&first)), 1);

        let changed = row("question-1", "{\"prompt\": 2}");
        let second = row("question-2", "{\"prompt\": 2}");
        assert_eq!(note(&seen, "node", &[changed.clone(), second.clone()]), 2);
        assert_eq!(note(&seen, "node", &[changed, second]), 0);
    }

    #[test]
    fn a_question_the_store_no_longer_holds_is_forgotten() {
        let seen = UnreadableQuestions::default();
        let unreadable = row("question-1", "{\"prompt\": 1}");
        assert_eq!(note(&seen, "node", std::slice::from_ref(&unreadable)), 1);
        assert_eq!(note(&seen, "node", &[]), 0);
        assert!(seen.0.lock().unwrap().is_empty());
        assert_eq!(note(&seen, "node", std::slice::from_ref(&unreadable)), 1);
    }
}
