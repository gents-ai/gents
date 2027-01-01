//! Documents layer: configuration documents, desired-state reconciliation, and views.
//!
//! Lean models live in `crates/gents/proofs/Proofs/Documents/`; test fixtures live in `src/test_support/` (`test-fixtures`).

mod behavior;
pub mod callback;
pub mod callback_plugin_handler;
pub mod callback_secret_fields;
mod compaction;
mod context;
mod datastore_tool_surface;
mod eval_definition;
mod eval_topology;
pub mod event_trigger;
pub mod inference_backend;
pub mod inference_defaults;
mod inference_execution;
mod inference_profile;
mod inference_sampling;
mod installation;
mod installation_validation;
mod lsp_catalog;
mod lsp_config;
pub mod memory_chunking;
pub mod operations;
mod projection_acp;
pub use projection_acp::parse_projection_resource_map;
pub mod agent_permission;
mod agent_target;
mod agent_tool_config;
pub mod automation;
pub mod backend_credential;
pub(crate) mod desired_state;
#[cfg(all(test, feature = "embedded-node"))]
mod detached_grant_fence_tests;
pub mod event_consumer;
pub mod event_source_cursor;
mod node_document_publication;
mod pack_config;
pub mod pack_origin;
pub mod pack_spec;
mod page;
pub mod patch;
pub mod plugin_allowed;
pub mod plugin_coordinate;
pub mod plugin_job_settings;
mod principal;
mod references;
mod schedule;
pub mod schedule_cron;
#[cfg(all(test, feature = "embedded-node"))]
mod schema_migration_gate_tests;
mod serde_helpers;
mod skill;
pub mod skills;
pub mod source_workspace;
mod surface_tool;
mod task;
pub mod task_delivery;
pub mod task_goal_declaration;
mod task_validation;
pub mod template;
pub mod tool_limits;
mod tool_modes;
mod tools;
#[cfg(all(test, feature = "embedded-node"))]
mod trigger_budget_contract;

pub use tool_modes::{BashMode, FileToolMode};
mod delete_tool;
mod trigger;
#[cfg(feature = "embedded-node")]
mod unattended_admission;
mod update_tool;
pub mod ux_page;
pub mod views;
mod voice_dictionary;
mod voice_listening;
mod voice_profile;
mod write_tool;

#[cfg(feature = "embedded-node")]
pub use principal::{load_default_agent_did, load_node};
pub use principal::{load_default_agent_did_in_txn, DefaultAgentSelection, Node};

pub use callback::{
    BuiltInCallback, Callback, CallbackBinding, CallbackHandler, CallbackInvocationOrigin,
    CallbackModule, PortCardinality, PortSpec, WorkspaceAgentSelection, WorkspaceReaderSelection,
};
pub use compaction::CompactionConfig;
pub use context::AgentContext;
pub use desired_state::body::{placement_bodies, PlacementDocument, PlacementDocuments};
pub(crate) use desired_state::plan::document_identity;
pub use desired_state::plan::{
    stale_expectation, DesiredStateApplyCounts, DesiredStateApplyDocument, DesiredStateApplyPlan,
    DesiredStateExpectation, DriftedDocument, StaleExpectation,
};
pub use desired_state::projection::canonical_struct_fields;
pub use desired_state::projection::{
    collection_supports_tenant_id, config_projection, decode_desired_state_document,
    desired_state_document_digest, stamp_tenant_metadata, strip_tenant_metadata,
};
pub use desired_state::read::{
    read_desired_state_document_in_txn, read_desired_state_documents_in_txn,
    read_desired_state_typed_in_txn, read_desired_state_typed_record_in_txn,
    read_desired_state_typed_records_in_txn, read_desired_state_typed_scoped_in_txn,
    read_record as read_desired_state_record_in_txn,
    read_record_scoped as read_desired_state_record_scoped_in_txn,
    read_records as read_desired_state_records_in_txn,
};
pub use desired_state::schema_fields::collection_is_installed;
pub use desired_state::validate::{
    event_trigger_document_field_names, validate_event_trigger_document_fields,
};
pub use desired_state::{
    apply_desired_state_plan, grant_node_administration, grant_selected_self_configuration,
    provision_admin_engineer, provision_default_admin_engineer, provision_tenant_engineer,
    revoke_node_administration,
};
pub use desired_state::{
    apply_desired_state_plan_with_node_binding, configuration_node_doc, ConfigurationNodeBinding,
};
pub use desired_state::{
    validate::validate_desired_state_plan, validate::OutcomeSourceSchemaError,
};
#[cfg(feature = "schema-gen")]
pub use eval_definition::live_prebaked_schemas;
pub use eval_definition::{
    eval_capture_kind_schema, eval_stage_field_schema, EvalCapture, EvalCase, EvalCheckRef,
    EvalContinuation, EvalDefinition, EvalFixtureDocument, EvalFixtureFile, EvalFixtures,
    EvalReducer, EvalSplit, EvalStage, EvalSubject, EvalSubjectFixture, EvalSubjectKind, EvalTier,
    LLM_JUDGE_CHECK, SUBJECT_FIXTURE_DOCUMENT_IDS,
};
pub use eval_topology::{
    case_node_count, case_topology_decision, cluster_token, cluster_token_nodes,
    CaseTopologyDecision, ClusterTokenKind, CLUSTER_NODES,
};
pub use installation::{
    ProjectionAcpBinding, ProjectionAcpObservation, RepositoryPlacement, ToolServiceRegistry,
};
pub use lsp_catalog::{builtin_catalog, CatalogServer};
pub use lsp_config::{apply_overrides, LspConfigDocument};
pub use node_document_publication::publish_node_child_in_txn;
pub use node_document_publication::publish_secret_configuration_in_txn;
pub use node_document_publication::registered_node_doc_in_txn;
pub use pack_config::{NodeExportConfig, PackConfig};
pub use references::references_of;
pub(crate) use references::RequiredReference;
pub use references::{ApplicationCollectionUsers, ConfigReferences, MissingReference};
#[cfg(feature = "embedded-node")]
pub use unattended_admission::observe_unattended_agent_in_txn;

#[cfg(feature = "embedded-node")]
pub use behavior::{list_agents, load_agent, load_agent_record};
pub use behavior::{request_workers_valid, resolve_wait_cap, wait_cap_valid, MAX_LEVEL_WORKERS};
pub use behavior::{write_agent_document, Agent};

pub use inference_backend::write_inference_backend_document;
pub use inference_backend::{backend_metadata_fields, write_inference_backend_in_txn};
pub use inference_backend::{list_inference_backends_in_txn, load_inference_backend_in_txn};
pub use inference_backend::{
    AdvertisedModel, BackendAuth, BackendAuthSelection, BackendAuthSelectionFields,
    BackendModelCatalog, ClaudePlatform, InferenceBackend, InferenceBackendMetadata,
    InferenceBackendObservation, InvalidBackendAuthSelection,
};
pub use inference_execution::{
    configured_loop_limit, InferenceExecution, InferenceRetryPolicy, MAX_DEADLINE_DURATION_SECS,
};
pub use inference_sampling::InferenceSampling;

pub use inference_profile::{
    default_inference_profile_id_for_agent, default_inference_profile_id_for_node,
    list_inference_profiles_for_tenant_in_txn, list_inference_profiles_in_txn,
    write_inference_profile_document, InferenceProfile,
};
#[cfg(feature = "embedded-node")]
pub use inference_profile::{list_inference_profile_records, load_inference_profile};

pub use delete_tool::DeleteToolDecl;
pub use serde_helpers::deserialize_default_on_null;
pub use serde_helpers::deserialize_dual_shape;
#[cfg(feature = "schema-gen")]
pub(crate) use serde_helpers::string_list_schema;
#[cfg(feature = "schema-gen")]
pub use serde_helpers::{accepts_null, noted, widen_schema};
pub(crate) use surface_tool::deserialize_optional_surface_tools;
pub use surface_tool::validate_surface_tool_names;
#[cfg(any(test, feature = "test-fixtures"))]
pub use surface_tool::{confirm_visible_datastore_tool, revalidate_datastore_tool_in_txn};
pub use surface_tool::{
    merge_datastore_tool_surfaces, MergedSurfaceTools, QueryToolDecl, SurfaceToolDecl, SIGNER_FIELD,
};
pub use surface_tool::{
    validate_datastore_surface, DatastoreSurfaceScope, DatastoreToolSource,
    DeselectedDatastoreTool, InstalledDataAuthority,
};
pub use tools::{
    load_agent_context_and_tools_in_txn, load_agent_tools_in_txn, tenant_engineer_tools,
};
pub use tools::{
    write_tools_document, write_tools_document_for_tenant_in_txn, write_tools_document_in_txn,
    ToolsWriteError,
};
pub use tools::{
    AgentTools, BashTools, BuiltInTools, CliTool, DatastoreTools, FileTools, HostTools,
    IntegrationTools, LspTools, MemoryRecall, PluginToolRef, RemoteServiceTools, RemoteToolStyle,
    RemoteTools, SelfConfigTools, Tools,
};
pub use update_tool::{UpdateToolDecl, DOC_ID_ARG};
pub use write_tool::{
    is_protected_or_managed_collection, reject_protected_collection_name, undeclared_field_refusal,
};
pub use write_tool::{
    is_reserved_builtin_tool_name, runtime_filled_refusal, OutputObligationDecision, WriteToolDecl,
    WriteToolField, WriteToolFieldFill, WriteToolOutputObligation, WriteToolOutputObligationScope,
    PROTECTED_DATASTORE_COLLECTIONS,
};

pub use agent_target::AgentTargetDocument;
pub use agent_tool_config::AgentToolConfig;

pub use datastore_tool_surface::{list_datastore_tool_surfaces, DatastoreToolSurfaceDocument};
pub use page::{
    declares_data_tool, is_snake_case_name, is_valid_ux_data_tool_name, list_pages,
    page_capability_allowed, page_data_call_allowed, page_eval_mutation_allowed,
    resolve_page_data_tool, suggest_snake_case_name, validate_page_capabilities,
    validate_page_data_against_surfaces, validate_page_data_with, validate_ux_data,
    PageDataProblem, PageDocument, UxDataSurface, MAX_PAGE_SOURCE_BYTES,
    MAX_UX_DATA_SURFACE_ID_LEN, PAGE_AREAS, PAGE_CAPABILITIES, PAGE_CAPABILITY_EVAL,
};
pub use skill::{SkillDocument, SKILL_FIELDS};
pub use voice_dictionary::{
    mentions, words, CompiledRewrite, CompiledScript, VoiceCorrection, VoiceDictionary,
    VoiceNumbers, VoiceRewrite, VoiceSay, VoiceSayings, VoiceScript, VoiceTerm, SAY_KEYS,
};
pub use voice_listening::VoiceListening;
pub use voice_profile::{VoiceProfile, VoiceSpeech, VoiceTranscription, VoiceTurn};

mod command_task_run;
pub use command_task_run::ensure_single_updated_command_task_run;
#[cfg(feature = "embedded-node")]
pub use command_task_run::{fail_manual_command_run, record_manual_command_run};

#[cfg(all(test, feature = "embedded-node"))]
pub use event_trigger::count_trigger_cursor_batch_queries;
#[cfg(feature = "embedded-node")]
pub use event_trigger::{
    disarm_one_shot_trigger_runtime_fields, load_trigger_cursors_batch,
    load_trigger_next_run_at_batch, lock_trigger_delivery, record_trigger_command_run,
    stop_trigger_for_budget, update_trigger_runtime_fields, TriggerCursor,
};
pub use event_trigger::{EventGroup, EventGroupCount, EventSource};
pub use event_trigger::{TriggerRuntimeUpdate, TRIGGER_CURSOR_BATCH_SIZE};
pub use schedule::{parse_once_at, Schedule, ScheduleCadence, ScheduleObservation};
pub use task::{Task, TaskCommand, TaskHook, TaskHookPhase};
pub use trigger::{
    CommandRun, CommandRunState, ConcurrencyMode, Trigger, TriggerObservation, TriggerSource,
    BUDGET_EXHAUSTED_STATUS, DEFAULT_MAX_FIRES_PER_HOUR,
};
pub mod trigger_explain;

#[cfg(feature = "embedded-node")]
use anyhow::Result;
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;

/// Runtime startup requires a Node created by an authenticated client.
#[cfg(feature = "embedded-node")]
pub async fn ensure_node(node: &std::sync::Arc<EmbeddedNode>, node_did: &str) -> Result<Node> {
    use anyhow::Context;
    anyhow::ensure!(!node_did.trim().is_empty(), "node DID must not be blank");
    load_node(node, node_did)
        .await?
        .context("Node must be created by an authenticated client")
}

#[cfg(all(test, feature = "embedded-node"))]
mod tests;

#[cfg(test)]
mod claude_platform_tests;
#[cfg(test)]
mod config_model_tests;
#[cfg(all(test, feature = "embedded-node"))]
mod create_gate_tests;
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub mod test_support;

/// The workspace-selection owner's reading of a Callback's selected Agents,
/// for the composition root to attach to every node.
pub fn callback_agent_selection() -> gents_store::config_client::CallbackAgentSelection {
    desired_state::callback_agent_selection()
}
