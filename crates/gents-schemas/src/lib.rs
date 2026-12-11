//! Vocabulary layer: dependency-free DefraDB GraphQL SDL schemas and built-in ACP policy IDs.
//!
//! Access policy YAML is generated from `crates/gents/proofs/Proofs/Store/Identity/`.

mod policy_ids;
pub use policy_ids::{BuiltInPolicy, HomePolicyIds, PUBLISHER_NODE_ID_FIELD};

pub const NODE_NAME: &str = "Node";
pub const NODE: &str = include_str!("../schemas/agent/node.graphql");
pub const ACCOUNT_DEVICE_GROUP_NAME: &str = "AccountDeviceGroup";
pub const ACCOUNT_DEVICE_GROUP: &str =
    include_str!("../schemas/agent/account_device_group.graphql");
pub const DEFAULT_AGENT_SELECTION_NAME: &str = "DefaultAgentSelection";
pub const DEFAULT_AGENT_SELECTION: &str =
    include_str!("../schemas/agent/default_agent_selection.graphql");
pub const AGENT_NAME: &str = "Agent";
pub const AGENT: &str = include_str!("../schemas/agent/agent.graphql");
pub const AGENT_CONTEXT_NAME: &str = "AgentContext";
pub const AGENT_CONTEXT: &str = include_str!("../schemas/agent/agent_context.graphql");
pub const COMPACTION_CONFIG_NAME: &str = "CompactionConfig";
pub const COMPACTION_CONFIG: &str = include_str!("../schemas/agent/compaction_config.graphql");
pub const AGENT_TARGET_NAME: &str = "AgentTarget";
pub const AGENT_TARGET: &str = include_str!("../schemas/agent/agent_target.graphql");
pub const NODE_RUNTIME_NAME: &str = "NodeRuntime";
pub const NODE_RUNTIME: &str = include_str!("../schemas/agent/node_runtime.graphql");
pub const NODE_READINESS_NAME: &str = "NodeReadiness";
pub const NODE_READINESS: &str = include_str!("../schemas/agent/node_readiness.graphql");
pub const OWED_DELIVERY_NAME: &str = "OwedDelivery";
pub const OWED_DELIVERY: &str = include_str!("../schemas/agent/owed_delivery.graphql");
pub const NODE_DIRECTORY_ENTRY_NAME: &str = "NodeDirectoryEntry";
pub const NODE_DIRECTORY_ENTRY: &str =
    include_str!("../schemas/agent/node_directory_entry.graphql");
pub const AGENT_REQUEST_NAME: &str = "AgentRequest";
pub const AGENT_REQUEST: &str = include_str!("../schemas/agent/agent_request.graphql");
pub const AGENT_REQUEST_BACKEND_WAIT_NAME: &str = "AgentRequestBackendWait";
pub const AGENT_REQUEST_BACKEND_WAIT: &str =
    include_str!("../schemas/agent/agent_request_backend_wait.graphql");
pub const AGENT_REQUEST_RETRY_BUDGET_NAME: &str = "AgentRequestRetryBudget";
pub const AGENT_REQUEST_RETRY_BUDGET: &str =
    include_str!("../schemas/agent/agent_request_retry_budget.graphql");
pub const AGENT_MESSAGE_NAME: &str = "AgentMessage";
pub const AGENT_MESSAGE: &str = include_str!("../schemas/agent/agent_message.graphql");
pub const AGENT_SESSION_NAME: &str = "AgentSession";
pub const AGENT_SESSION: &str = include_str!("../schemas/agent/agent_session.graphql");
pub const AGENT_SESSION_INTERRUPT_NAME: &str = "AgentSessionInterrupt";
pub const AGENT_SESSION_INTERRUPT: &str =
    include_str!("../schemas/agent/agent_session_interrupt.graphql");
pub const AGENT_OWNERSHIP_POLICY: &str =
    include_str!("../schemas/agent/agent_ownership_policy.yaml");
pub const AGENT_OWNERSHIP_POLICY_TRANSPORT_V2: &str =
    include_str!("../schemas/agent/agent_ownership_policy_v2.yaml");
pub const SESSION_POLICY_RESOURCE: &str = "sessions";
pub const GOAL_NAME: &str = "Goal";
pub const GOAL: &str = include_str!("../schemas/agent/goal.graphql");
pub const PACK_INSTALLATION_NAME: &str = "PackInstallation";
pub const PACK_INSTALLATION: &str = include_str!("../schemas/agent/pack_installation.graphql");
pub const GOAL_CREATION_CLAIM_NAME: &str = "GoalCreationClaim";
pub const GOAL_CREATION_CLAIM: &str = include_str!("../schemas/agent/goal_creation_claim.graphql");
pub const GOAL_STOP_POLICY_NAME: &str = "GoalStopPolicy";
pub const GOAL_STOP_POLICY: &str = include_str!("../schemas/agent/goal_stop_policy.graphql");
pub const MAILBOX_ITEM_NAME: &str = "MailboxItem";
pub const MAILBOX_ITEM: &str = include_str!("../schemas/agent/mailbox_item.graphql");
pub const MAILBOX_POLICY: &str = include_str!("../schemas/agent/mailbox_policy.yaml");
pub const MAILBOX_POLICY_RESOURCE: &str = "mailbox_items";
pub const AGENT_TOOL_CALL_NAME: &str = "AgentToolCall";
pub const AGENT_TOOL_CALL: &str = include_str!("../schemas/agent/agent_tool_call.graphql");
pub const AGENT_TOOL_CONTROL_NAME: &str = "AgentToolControl";
pub const AGENT_TOOL_CONTROL: &str = include_str!("../schemas/agent/agent_tool_control.graphql");
pub const AGENT_TOOL_CONTROL_CLAIM_NAME: &str = "AgentToolControlClaim";
pub const AGENT_TOOL_CONTROL_CLAIM: &str =
    include_str!("../schemas/agent/agent_tool_control_claim.graphql");
pub const TOOL_FILE_CHANGE_NAME: &str = "ToolFileChange";
pub const TOOL_FILE_CONTENT_NAME: &str = "ToolFileContent";
pub const TOOL_FILE_CHANGE: &str = include_str!("../schemas/agent/tool_file_change.graphql");
pub const TOOL_FILE_CONTENT: &str = include_str!("../schemas/agent/tool_file_content.graphql");
pub const TOOL_FILE_INVENTORY_NAME: &str = "ToolFileInventory";
pub const TOOL_FILE_INVENTORY: &str = include_str!("../schemas/agent/tool_file_inventory.graphql");
pub const TOOL_FILE_CHANGE_POLICY: &str =
    include_str!("../schemas/agent/tool_file_change_policy.yaml");
pub const TOOL_FILE_CHANGE_POLICY_RESOURCE: &str = "file_images";
pub const AGENT_OUTPUT_SEGMENT_NAME: &str = "AgentOutputSegment";
pub const AGENT_OUTPUT_SEGMENT: &str =
    include_str!("../schemas/agent/agent_output_segment.graphql");
pub const COMPACTION_ENTRY_NAME: &str = "CompactionEntry";
pub const COMPACTION_ENTRY: &str = include_str!("../schemas/agent/compaction_entry.graphql");
pub const RENDERED_REQUEST_NAME: &str = "RenderedRequest";
pub const RENDERED_REQUEST: &str = include_str!("../schemas/agent/rendered_request.graphql");
pub const RENDERED_REQUEST_BLOCK_NAME: &str = "RenderedRequestBlock";
pub const RENDERED_REQUEST_BLOCK: &str =
    include_str!("../schemas/agent/rendered_request_block.graphql");
pub const PROVIDER_CONTEXT_REDUCTION_NAME: &str = "ProviderContextReduction";
pub const PROVIDER_CONTEXT_REDUCTION: &str =
    include_str!("../schemas/agent/provider_context_reduction.graphql");
pub const PROJECTION_ACP_BINDING_NAME: &str = "ProjectionAcpBinding";
pub const PROJECTION_ACP_BINDING: &str =
    include_str!("../schemas/agent/projection_acp_binding.graphql");
pub const TOOLS_NAME: &str = "Tools";
pub const TOOLS: &str = include_str!("../schemas/agent/tools.graphql");
pub const SKILL_NAME: &str = "Skill";
pub const SKILL: &str = include_str!("../schemas/agent/skill.graphql");
pub const PAGE_NAME: &str = "Page";
pub const PAGE: &str = include_str!("../schemas/agent/page.graphql");
pub const PLUGIN_SOURCE_NAME: &str = "PluginSource";
pub const PLUGIN_SOURCE: &str = include_str!("../schemas/agent/plugin_source.graphql");
pub const SOURCE_WORKSPACE_NAME: &str = "SourceWorkspace";
pub const SOURCE_WORKSPACE: &str = include_str!("../schemas/agent/source_workspace.graphql");
pub const SOURCE_FILE_NAME: &str = "SourceFile";
pub const SOURCE_FILE: &str = include_str!("../schemas/agent/source_file.graphql");
pub const SOURCE_RECEIPT_NAME: &str = "SourceReceipt";
pub const SOURCE_RECEIPT: &str = include_str!("../schemas/agent/source_receipt.graphql");
pub const DATASTORE_TOOL_SURFACE_NAME: &str = "DatastoreToolSurface";
pub const DATASTORE_TOOL_SURFACE: &str =
    include_str!("../schemas/agent/datastore_tool_surface.graphql");
pub const CLIENT_JOURNAL_POLICY: &str = include_str!("../schemas/agent/client_journal_policy.yaml");
pub const CLIENT_JOURNAL_POLICY_RESOURCE: &str = "journals";
pub const CLIENT_OUTBOX_SEQUENCE_NAME: &str = "ClientOutboxSequence";
pub const CLIENT_OUTBOX_SEQUENCE: &str =
    include_str!("../schemas/agent/client_outbox_sequence.graphql");
pub const CLIENT_AUTHORED_SUBMISSION_NAME: &str = "ClientAuthoredSubmission";
pub const CLIENT_AUTHORED_SUBMISSION: &str =
    include_str!("../schemas/agent/client_authored_submission.graphql");
pub const PENDING_CHAT_SUBMISSION_NAME: &str = "PendingChatSubmission";
pub const PENDING_CHAT_SUBMISSION: &str =
    include_str!("../schemas/agent/pending_chat_submission.graphql");
pub const WORKSPACE_ROOT_NAME: &str = "WorkspaceRoot";
pub const WORKSPACE_ROOT: &str = include_str!("../schemas/agent/workspace_root.graphql");
pub const ISOLATED_WORKSPACE_NAME: &str = "IsolatedWorkspace";
pub const ISOLATED_WORKSPACE: &str = include_str!("../schemas/agent/isolated_workspace.graphql");
pub const WORKSPACE_PLACEMENT_NAME: &str = "WorkspacePlacement";
pub const WORKSPACE_PLACEMENT: &str = include_str!("../schemas/agent/workspace_placement.graphql");
pub const REPOSITORY_PLACEMENT_NAME: &str = "RepositoryPlacement";
pub const REPOSITORY_PLACEMENT: &str =
    include_str!("../schemas/agent/repository_placement.graphql");
pub const WORKSPACE_BINDING_NAME: &str = "WorkspaceBinding";
pub const WORKSPACE_BINDING: &str = include_str!("../schemas/agent/workspace_binding.graphql");
pub const WORKSPACE_RECEIPT_NAME: &str = "WorkspaceReceipt";
pub const WORKSPACE_RECEIPT: &str = include_str!("../schemas/agent/workspace_receipt.graphql");
pub const EVENT_SOURCE_CURSOR_NAME: &str = "EventSourceCursor";
pub const EVENT_SOURCE_CURSOR: &str = include_str!("../schemas/agent/event_source_cursor.graphql");
pub const CERTIFIED_ASSIGNMENT_STATE_NAME: &str = "CertifiedAssignmentState";
pub const CERTIFIED_ASSIGNMENT_STATE: &str =
    include_str!("../schemas/agent/certified_assignment_state.graphql");
pub const TRIGGER_FIRE_NAME: &str = "TriggerFire";
pub const TRIGGER_FIRE: &str = include_str!("../schemas/agent/trigger_fire.graphql");
pub const FIRE_OUTCOME_NAME: &str = "FireOutcome";
pub const FIRE_OUTCOME: &str = include_str!("../schemas/agent/fire_outcome.graphql");
pub const TRIGGER_NAME: &str = "Trigger";
pub const TRIGGER: &str = include_str!("../schemas/agent/trigger.graphql");
pub const CALLBACK_NAME: &str = "Callback";
pub const CALLBACK: &str = include_str!("../schemas/agent/callback.graphql");
pub const EVENT_SOURCE_NAME: &str = "EventSource";
pub const EVENT_SOURCE: &str = include_str!("../schemas/agent/event_source.graphql");
pub const CALLBACK_MODULE_NAME: &str = "CallbackModule";
pub const CALLBACK_MODULE: &str = include_str!("../schemas/agent/callback_module.graphql");
pub const CALLBACK_BINDING_NAME: &str = "CallbackBinding";
pub const CALLBACK_BINDING: &str = include_str!("../schemas/agent/callback_binding.graphql");
pub const CALLBACK_INVOCATION_NAME: &str = "CallbackInvocation";
pub const CALLBACK_INVOCATION: &str = include_str!("../schemas/agent/callback_invocation.graphql");
pub const CALLBACK_RESULT_NAME: &str = "CallbackResult";
pub const CALLBACK_RESULT: &str = include_str!("../schemas/agent/callback_result.graphql");
pub const TASK_NAME: &str = "Task";
pub const TASK: &str = include_str!("../schemas/agent/task.graphql");
pub const COMMAND_TASK_RUN_NAME: &str = "CommandTaskRun";
pub const COMMAND_TASK_RUN: &str = include_str!("../schemas/agent/command_task_run.graphql");
pub const SCHEDULE_NAME: &str = "Schedule";
pub const SCHEDULE: &str = include_str!("../schemas/agent/schedule.graphql");
pub const EVENT_GROUP_STATE_NAME: &str = "EventGroupState";
pub const EVENT_GROUP_STATE: &str = include_str!("../schemas/agent/event_group_state.graphql");
pub const EVAL_DEFINITION_NAME: &str = "EvalDefinition";
pub const EVAL_DEFINITION: &str = include_str!("../schemas/agent/eval_definition.graphql");
pub const EVAL_RUN_NAME: &str = "EvalRun";
pub const EVAL_RUN: &str = include_str!("../schemas/agent/eval_run.graphql");
pub const EVAL_TRIAL_NAME: &str = "EvalTrial";
pub const EVAL_TRIAL: &str = include_str!("../schemas/agent/eval_trial.graphql");
pub const EVAL_VERDICT_NAME: &str = "EvalVerdict";
pub const EVAL_VERDICT: &str = include_str!("../schemas/agent/eval_verdict.graphql");
pub const OPTIMIZATION_JOB_NAME: &str = "OptimizationJob";
pub const OPTIMIZATION_JOB: &str = include_str!("../schemas/agent/optimization_job.graphql");
pub const PEER_PAIRING_DESIRED_NAME: &str = "PeerPairingDesired";
pub const PEER_PAIRING_DESIRED: &str =
    include_str!("../schemas/agent/peer_pairing_desired.graphql");
pub const DATA_PLANE_PAIRING_DESIRED_NAME: &str = "DataPlanePairingDesired";
pub const DATA_PLANE_PAIRING_DESIRED: &str =
    include_str!("../schemas/agent/data_plane_pairing_desired.graphql");
pub const PEER_PAIRING_APPLIED_NAME: &str = "PeerPairingApplied";
pub const PEER_PAIRING_APPLIED: &str =
    include_str!("../schemas/agent/peer_pairing_applied.graphql");
pub const PEER_REGISTRY_NAME: &str = "PeerRegistry";
pub const PEER_REGISTRY: &str = include_str!("../schemas/agent/peer_registry.graphql");
pub const NETWORK_NAME: &str = "Network";
pub const NETWORK: &str = include_str!("../schemas/agent/network.graphql");
pub const NETWORK_ADMIN_PIN_NAME: &str = "NetworkAdminPin";
pub const NETWORK_ADMIN_PIN: &str = include_str!("../schemas/agent/network_admin_pin.graphql");
pub const NETWORK_ENROLLMENT_REQUEST_NAME: &str = "NetworkEnrollmentRequest";
pub const NETWORK_ENROLLMENT_REQUEST: &str =
    include_str!("../schemas/agent/network_enrollment_request.graphql");
pub const NETWORK_ENROLLMENT_DECISION_NAME: &str = "NetworkEnrollmentDecision";
pub const NETWORK_ENROLLMENT_DECISION: &str =
    include_str!("../schemas/agent/network_enrollment_decision.graphql");
pub const NETWORK_AUTHORIZATION_REVISION_NAME: &str = "NetworkAuthorizationRevision";
pub const NETWORK_AUTHORIZATION_REVISION: &str =
    include_str!("../schemas/agent/network_authorization_revision.graphql");
pub const NETWORK_ENROLLMENT_ROUTE_RECEIPT_NAME: &str = "NetworkEnrollmentRouteReceipt";
pub const NETWORK_ENROLLMENT_ROUTE_RECEIPT: &str =
    include_str!("../schemas/agent/network_enrollment_route_receipt.graphql");
pub const CLIENT_RUNTIME_ACCESS_REQUEST_NAME: &str = "ClientRuntimeAccessRequest";
pub const CLIENT_RUNTIME_ACCESS_REQUEST: &str =
    include_str!("../schemas/agent/client_runtime_access_request.graphql");
pub const NETWORK_ENROLLMENT_GRANT_NAME: &str = "NetworkEnrollmentGrant";
pub const NETWORK_ENROLLMENT_GRANT: &str =
    include_str!("../schemas/agent/network_enrollment_grant.graphql");
pub const ENROLLMENT_OPERATOR_NONCE_NAME: &str = "EnrollmentOperatorNonce";
pub const ENROLLMENT_OPERATOR_NONCE: &str =
    include_str!("../schemas/agent/enrollment_operator_nonce.graphql");
pub const ENROLLMENT_RENEWAL_POLICY_NAME: &str = "EnrollmentRenewalPolicy";
pub const ENROLLMENT_RENEWAL_POLICY: &str =
    include_str!("../schemas/agent/enrollment_renewal_policy.graphql");
pub const ENROLLMENT_RENEWAL_INTENT_NAME: &str = "EnrollmentRenewalIntent";
pub const ENROLLMENT_RENEWAL_INTENT: &str =
    include_str!("../schemas/agent/enrollment_renewal_intent.graphql");
pub const ENROLLMENT_RENEWAL_OFFER_NAME: &str = "EnrollmentRenewalOffer";
pub const ENROLLMENT_RENEWAL_OFFER: &str =
    include_str!("../schemas/agent/enrollment_renewal_offer.graphql");
pub const FILE_INVENTORY_REQUEST_NAME: &str = "FileInventoryRequest";
pub const FILE_INVENTORY_REQUEST: &str =
    include_str!("../schemas/agent/file_inventory_request.graphql");
pub const FILE_INVENTORY_PROGRESS_NAME: &str = "FileInventoryProgress";
pub const FILE_INVENTORY_PROGRESS: &str =
    include_str!("../schemas/agent/file_inventory_progress.graphql");
pub const FILE_INVENTORY_REPLY_NAME: &str = "FileInventoryReply";
pub const FILE_INVENTORY_REPLY: &str =
    include_str!("../schemas/agent/file_inventory_reply.graphql");

pub const AGENT_SESSION_INPUT_EDIT_NAME: &str = "AgentSessionInputEdit";
pub const AGENT_SESSION_INPUT_EDIT: &str =
    include_str!("../schemas/agent/agent_session_input_edit.graphql");

pub const AGENT_SESSION_GOAL_CONTROL_NAME: &str = "AgentSessionGoalControl";
pub const AGENT_SESSION_GOAL_CONTROL: &str =
    include_str!("../schemas/agent/agent_session_goal_control.graphql");
pub const AGENT_SESSION_GOAL_RECEIPT_NAME: &str = "AgentSessionGoalReceipt";
pub const AGENT_SESSION_GOAL_RECEIPT: &str =
    include_str!("../schemas/agent/agent_session_goal_receipt.graphql");
pub const GOAL_OBSERVATION_NAME: &str = "GoalObservation";
pub const GOAL_OBSERVATION: &str = include_str!("../schemas/agent/goal_observation.graphql");

pub const AGENT_MEMORY_NAME: &str = "AgentMemory";
pub const AGENT_MEMORY: &str = include_str!("../schemas/agent/agent_memory.graphql");
pub const AGENT_MEMORY_PROBLEM_NAME: &str = "AgentMemoryProblem";
pub const AGENT_MEMORY_PROBLEM: &str =
    include_str!("../schemas/agent/agent_memory_problem.graphql");
pub const AGENT_MEMORY_ATTEMPT_NAME: &str = "AgentMemoryAttempt";
pub const AGENT_MEMORY_ATTEMPT: &str =
    include_str!("../schemas/agent/agent_memory_attempt.graphql");
pub const AGENT_MEMORY_OUTCOME_NAME: &str = "AgentMemoryOutcome";
pub const AGENT_MEMORY_OUTCOME: &str =
    include_str!("../schemas/agent/agent_memory_outcome.graphql");
pub const AGENT_MEMORY_ALIAS_NAME: &str = "AgentMemoryAlias";
pub const AGENT_MEMORY_ALIAS: &str = include_str!("../schemas/agent/agent_memory_alias.graphql");
pub const AGENT_MEMORY_ALIAS_GUARD_NAME: &str = "AgentMemoryAliasGuard";
pub const AGENT_MEMORY_ALIAS_GUARD: &str =
    include_str!("../schemas/agent/agent_memory_alias_guard.graphql");

pub const SESSION_SEARCH_CHUNK_NAME: &str = "SessionSearchChunk";
pub const SESSION_SEARCH_CHUNK: &str =
    include_str!("../schemas/agent/session_search_chunk.graphql");
pub const EXTERNAL_IMPORT_CURSOR_NAME: &str = "ExternalImportCursor";
pub const EXTERNAL_IMPORT_CURSOR: &str =
    include_str!("../schemas/agent/external_import_cursor.graphql");

pub const ALL: &[&str] = &[
    NODE,
    ACCOUNT_DEVICE_GROUP,
    DEFAULT_AGENT_SELECTION,
    AGENT,
    COMPACTION_CONFIG,
    AGENT_CONTEXT,
    AGENT_TARGET,
    NODE_RUNTIME,
    NODE_READINESS,
    OWED_DELIVERY,
    NODE_DIRECTORY_ENTRY,
    TOOLS,
    SKILL,
    DATASTORE_TOOL_SURFACE,
    PAGE,
    PLUGIN_SOURCE,
    SOURCE_WORKSPACE,
    SOURCE_FILE,
    SOURCE_RECEIPT,
    CLIENT_OUTBOX_SEQUENCE,
    CLIENT_AUTHORED_SUBMISSION,
    PENDING_CHAT_SUBMISSION,
    WORKSPACE_ROOT,
    ISOLATED_WORKSPACE,
    WORKSPACE_PLACEMENT,
    REPOSITORY_PLACEMENT,
    WORKSPACE_BINDING,
    WORKSPACE_RECEIPT,
    CALLBACK,
    EVENT_SOURCE,
    TRIGGER,
    EVENT_SOURCE_CURSOR,
    CERTIFIED_ASSIGNMENT_STATE,
    TRIGGER_FIRE,
    FIRE_OUTCOME,
    CALLBACK_MODULE,
    CALLBACK_BINDING,
    CALLBACK_INVOCATION,
    CALLBACK_RESULT,
    AGENT_REQUEST,
    AGENT_REQUEST_BACKEND_WAIT,
    AGENT_REQUEST_RETRY_BUDGET,
    AGENT_OUTPUT_SEGMENT,
    AGENT_SESSION,
    AGENT_SESSION_INTERRUPT,
    GOAL,
    GOAL_CREATION_CLAIM,
    GOAL_STOP_POLICY,
    MAILBOX_ITEM,
    AGENT_MESSAGE,
    AGENT_TOOL_CALL,
    TOOL_FILE_CHANGE,
    TOOL_FILE_CONTENT,
    TOOL_FILE_INVENTORY,
    COMPACTION_ENTRY,
    RENDERED_REQUEST,
    RENDERED_REQUEST_BLOCK,
    PROVIDER_CONTEXT_REDUCTION,
    PROJECTION_ACP_BINDING,
    TASK,
    COMMAND_TASK_RUN,
    SCHEDULE,
    EVENT_GROUP_STATE,
    PEER_PAIRING_DESIRED,
    DATA_PLANE_PAIRING_DESIRED,
    PEER_PAIRING_APPLIED,
    PEER_REGISTRY,
    NETWORK,
    NETWORK_ADMIN_PIN,
    NETWORK_ENROLLMENT_REQUEST,
    NETWORK_ENROLLMENT_DECISION,
    NETWORK_AUTHORIZATION_REVISION,
    NETWORK_ENROLLMENT_ROUTE_RECEIPT,
    ENROLLMENT_OPERATOR_NONCE,
    NETWORK_ENROLLMENT_GRANT,
    CLIENT_RUNTIME_ACCESS_REQUEST,
    ENROLLMENT_RENEWAL_POLICY,
    ENROLLMENT_RENEWAL_INTENT,
    ENROLLMENT_RENEWAL_OFFER,
    FILE_INVENTORY_REQUEST,
    FILE_INVENTORY_REPLY,
    FILE_INVENTORY_PROGRESS,
    AGENT_SESSION_INPUT_EDIT,
    AGENT_SESSION_GOAL_CONTROL,
    AGENT_SESSION_GOAL_RECEIPT,
    AGENT_TOOL_CONTROL,
    AGENT_TOOL_CONTROL_CLAIM,
    GOAL_OBSERVATION,
    EVAL_DEFINITION,
    EVAL_RUN,
    EVAL_TRIAL,
    EVAL_VERDICT,
    OPTIMIZATION_JOB,
    PACK_INSTALLATION,
    AGENT_MEMORY,
    AGENT_MEMORY_PROBLEM,
    AGENT_MEMORY_ATTEMPT,
    AGENT_MEMORY_OUTCOME,
    AGENT_MEMORY_ALIAS,
    AGENT_MEMORY_ALIAS_GUARD,
    SESSION_SEARCH_CHUNK,
    EXTERNAL_IMPORT_CURSOR,
];

pub const ALL_COLLECTION_NAMES: &[&str] = &[
    NODE_NAME,
    ACCOUNT_DEVICE_GROUP_NAME,
    DEFAULT_AGENT_SELECTION_NAME,
    AGENT_NAME,
    COMPACTION_CONFIG_NAME,
    AGENT_CONTEXT_NAME,
    AGENT_TARGET_NAME,
    NODE_RUNTIME_NAME,
    NODE_READINESS_NAME,
    OWED_DELIVERY_NAME,
    NODE_DIRECTORY_ENTRY_NAME,
    TOOLS_NAME,
    SKILL_NAME,
    DATASTORE_TOOL_SURFACE_NAME,
    PAGE_NAME,
    PLUGIN_SOURCE_NAME,
    SOURCE_WORKSPACE_NAME,
    SOURCE_FILE_NAME,
    SOURCE_RECEIPT_NAME,
    CLIENT_OUTBOX_SEQUENCE_NAME,
    CLIENT_AUTHORED_SUBMISSION_NAME,
    PENDING_CHAT_SUBMISSION_NAME,
    WORKSPACE_ROOT_NAME,
    ISOLATED_WORKSPACE_NAME,
    WORKSPACE_PLACEMENT_NAME,
    REPOSITORY_PLACEMENT_NAME,
    WORKSPACE_BINDING_NAME,
    WORKSPACE_RECEIPT_NAME,
    CALLBACK_NAME,
    EVENT_SOURCE_NAME,
    TRIGGER_NAME,
    EVENT_SOURCE_CURSOR_NAME,
    CERTIFIED_ASSIGNMENT_STATE_NAME,
    TRIGGER_FIRE_NAME,
    FIRE_OUTCOME_NAME,
    CALLBACK_MODULE_NAME,
    CALLBACK_BINDING_NAME,
    CALLBACK_INVOCATION_NAME,
    CALLBACK_RESULT_NAME,
    AGENT_REQUEST_NAME,
    AGENT_REQUEST_BACKEND_WAIT_NAME,
    AGENT_REQUEST_RETRY_BUDGET_NAME,
    AGENT_OUTPUT_SEGMENT_NAME,
    AGENT_SESSION_NAME,
    AGENT_SESSION_INTERRUPT_NAME,
    GOAL_NAME,
    GOAL_CREATION_CLAIM_NAME,
    GOAL_STOP_POLICY_NAME,
    MAILBOX_ITEM_NAME,
    AGENT_MESSAGE_NAME,
    AGENT_TOOL_CALL_NAME,
    TOOL_FILE_CHANGE_NAME,
    TOOL_FILE_CONTENT_NAME,
    TOOL_FILE_INVENTORY_NAME,
    COMPACTION_ENTRY_NAME,
    RENDERED_REQUEST_NAME,
    RENDERED_REQUEST_BLOCK_NAME,
    PROVIDER_CONTEXT_REDUCTION_NAME,
    PROJECTION_ACP_BINDING_NAME,
    TASK_NAME,
    COMMAND_TASK_RUN_NAME,
    SCHEDULE_NAME,
    EVENT_GROUP_STATE_NAME,
    PEER_PAIRING_DESIRED_NAME,
    DATA_PLANE_PAIRING_DESIRED_NAME,
    PEER_PAIRING_APPLIED_NAME,
    PEER_REGISTRY_NAME,
    NETWORK_NAME,
    NETWORK_ADMIN_PIN_NAME,
    NETWORK_ENROLLMENT_REQUEST_NAME,
    NETWORK_ENROLLMENT_DECISION_NAME,
    NETWORK_AUTHORIZATION_REVISION_NAME,
    NETWORK_ENROLLMENT_ROUTE_RECEIPT_NAME,
    ENROLLMENT_OPERATOR_NONCE_NAME,
    NETWORK_ENROLLMENT_GRANT_NAME,
    CLIENT_RUNTIME_ACCESS_REQUEST_NAME,
    ENROLLMENT_RENEWAL_POLICY_NAME,
    ENROLLMENT_RENEWAL_INTENT_NAME,
    ENROLLMENT_RENEWAL_OFFER_NAME,
    FILE_INVENTORY_REQUEST_NAME,
    FILE_INVENTORY_REPLY_NAME,
    FILE_INVENTORY_PROGRESS_NAME,
    AGENT_SESSION_INPUT_EDIT_NAME,
    AGENT_SESSION_GOAL_CONTROL_NAME,
    AGENT_SESSION_GOAL_RECEIPT_NAME,
    AGENT_TOOL_CONTROL_NAME,
    AGENT_TOOL_CONTROL_CLAIM_NAME,
    GOAL_OBSERVATION_NAME,
    EVAL_DEFINITION_NAME,
    EVAL_RUN_NAME,
    EVAL_TRIAL_NAME,
    EVAL_VERDICT_NAME,
    OPTIMIZATION_JOB_NAME,
    PACK_INSTALLATION_NAME,
    AGENT_MEMORY_NAME,
    AGENT_MEMORY_PROBLEM_NAME,
    AGENT_MEMORY_ATTEMPT_NAME,
    AGENT_MEMORY_OUTCOME_NAME,
    AGENT_MEMORY_ALIAS_NAME,
    AGENT_MEMORY_ALIAS_GUARD_NAME,
    SESSION_SEARCH_CHUNK_NAME,
    EXTERNAL_IMPORT_CURSOR_NAME,
];

/// The discovery and enrollment documents Gents' own routes carry across a
/// runtime boundary. Application data crosses only on a node's explicit pairing,
/// never on these routes.
pub const REPLICATED_PROTOCOL_COLLECTION_NAMES: &[&str] = &[
    PEER_REGISTRY_NAME,
    NODE_DIRECTORY_ENTRY_NAME,
    NETWORK_NAME,
    NETWORK_ENROLLMENT_REQUEST_NAME,
    NETWORK_ENROLLMENT_DECISION_NAME,
    NETWORK_AUTHORIZATION_REVISION_NAME,
    NETWORK_ENROLLMENT_ROUTE_RECEIPT_NAME,
    ENROLLMENT_RENEWAL_INTENT_NAME,
    ENROLLMENT_RENEWAL_OFFER_NAME,
];

pub fn is_replicated_protocol_collection(name: &str) -> bool {
    REPLICATED_PROTOCOL_COLLECTION_NAMES.contains(&name)
}

pub const BRANCHABLE_COLLECTION_NAMES: &[&str] = REPLICATED_PROTOCOL_COLLECTION_NAMES;

/// Sensitive runtime facts that stay on the runtime node; every broad
/// replication catalog filters these names explicitly.
pub const LOCAL_AUDIT_COLLECTION_NAMES: &[&str] = &[
    RENDERED_REQUEST_NAME,
    RENDERED_REQUEST_BLOCK_NAME,
    PROVIDER_CONTEXT_REDUCTION_NAME,
    EVAL_DEFINITION_NAME,
    EVAL_VERDICT_NAME,
    OPTIMIZATION_JOB_NAME,
];

/// Representative local families; the positive protocol allowlist is exhaustive.
pub const LOCAL_ONLY_COLLECTION_NAMES: &[&str] = &[
    AGENT_NAME,
    CALLBACK_BINDING_NAME,
    CALLBACK_INVOCATION_NAME,
    CALLBACK_RESULT_NAME,
    NETWORK_ADMIN_PIN_NAME,
    ENROLLMENT_OPERATOR_NONCE_NAME,
    NETWORK_ENROLLMENT_GRANT_NAME,
    CLIENT_RUNTIME_ACCESS_REQUEST_NAME,
    ENROLLMENT_RENEWAL_POLICY_NAME,
    FILE_INVENTORY_REPLY_NAME,
    FILE_INVENTORY_PROGRESS_NAME,
    OWED_DELIVERY_NAME,
    CLIENT_OUTBOX_SEQUENCE_NAME,
    CLIENT_AUTHORED_SUBMISSION_NAME,
    PENDING_CHAT_SUBMISSION_NAME,
];

pub fn is_local_audit_collection(name: &str) -> bool {
    LOCAL_AUDIT_COLLECTION_NAMES.contains(&name)
}

pub fn is_local_only_collection(name: &str) -> bool {
    !is_replicated_protocol_collection(name)
}

/// A schema collection, named exactly as its SDL `type`.
pub trait Collection {
    const NAME: &'static str;
}

pub trait FieldSelection<C>: Sized {
    fn field<K>(self, field: Field<C, K>) -> Self;
}

pub trait SelectFields: Collection + Sized {
    fn select_fields<S>(selection: S) -> S
    where
        S: FieldSelection<Self>;
}

/// A collection keyed by the node, session and requester that own a session.
/// Implemented by the generator for every type that declares all three.
pub trait SessionScoped: Collection + Sized {
    const NODE_DID: Field<Self, kind::Str>;
    const SESSION_ID: Field<Self, kind::Str>;
    const REQUESTER_DID: Field<Self, kind::Str>;
}

/// Scalar kinds a schema field can declare. They select which Rust values a
/// field accepts in filters and inputs, and the GraphQL variable type that
/// carries them.
pub mod kind {
    pub struct Relation<C>(std::marker::PhantomData<fn() -> C>);

    pub trait Kind {
        const GRAPHQL: &'static str;
    }

    macro_rules! kinds {
        ($($name:ident => $graphql:literal),* $(,)?) => {
            $(
                #[derive(Debug, Clone, Copy, PartialEq, Eq)]
                pub enum $name {}
                impl Kind for $name {
                    const GRAPHQL: &'static str = $graphql;
                }
            )*
        };
    }

    kinds! {
        Str => "String",
        Int => "Int",
        Float => "Float",
        Bool => "Boolean",
        DateTime => "DateTime",
        Json => "JSON",
        Blob => "Blob",
        StrList => "[String!]",
        IntList => "[Int!]",
        Float32List => "[Float32!]",
        DocId => "ID",
    }
}

/// One field of collection `C` holding a value of kind `K`. Generated from the
/// SDL, so a name that leaves the schema stops compiling at every use.
pub struct Field<C, K> {
    name: &'static str,
    marker: std::marker::PhantomData<fn() -> (C, K)>,
}

impl<C, K> Field<C, K> {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            marker: std::marker::PhantomData,
        }
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl<C, K> Clone for Field<C, K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C, K> Copy for Field<C, K> {}

impl<C, K> std::fmt::Debug for Field<C, K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

/// Field constants for every collection in the bundle, one module per type.
pub mod fields {
    include!(concat!(env!("OUT_DIR"), "/fields.rs"));
}

#[cfg(test)]
mod field_tests {
    use super::fields::{agent_request, callback_invocation};
    use super::Collection;

    #[test]
    fn generated_fields_follow_the_sdl() {
        assert_eq!(
            <agent_request::Doc as Collection>::NAME,
            AGENT_REQUEST_NAME_CHECK
        );
        assert_eq!(agent_request::LIFECYCLE_STATE.name(), "lifecycle_state");
        assert_eq!(agent_request::DOC_ID.name(), "_docID");
        for name in agent_request::FIELD_NAMES {
            assert!(super::AGENT_REQUEST.contains(&format!("{name}:")));
        }
        assert_eq!(
            <callback_invocation::Doc as Collection>::NAME,
            "CallbackInvocation"
        );
        assert!(callback_invocation::FIELD_NAMES.contains(&"invocation_id"));
    }

    const AGENT_REQUEST_NAME_CHECK: &str = super::AGENT_REQUEST_NAME;
}
