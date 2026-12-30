mod action_plan;
pub mod adapter;
mod artifact;
pub use artifact::ArtifactGrant;
mod binding;
mod documents;
pub mod executor;
mod instructions;
pub mod journal;
#[cfg(feature = "embedded-node")]
pub mod overlay;
mod path_capability;
mod publication;
#[cfg(feature = "embedded-node")]
mod quickstart;
pub mod root_resolution;
#[cfg(feature = "embedded-node")]
pub mod runtime;
pub mod sandbox;
mod transition;

pub use action_plan::{
    action_plan_canonical_json, canonical_json_string, parse_action_plan_json, ACTION_PLAN_ABI,
};
pub use action_plan::{
    emit_cleanup_workspace_plan, emit_create_workspace_plan, emit_freeze_workspace_base_plan,
    emit_integrate_workspace_plan, emit_seal_workspace_plan, ActionPlan, CleanupWorkspaceAction,
    CreateWorkspaceAction, CreationPolicy, FreezeWorkspaceBaseAction, HostAction, IntegrateMode,
    IntegrateWorkspaceAction, SealWorkspaceAction, WorkspaceAdapterKind, WorkspaceReaderBinding,
    CAP_CLEANUP_WORKSPACE, CAP_CLONE_ARTIFACTS, CAP_CREATE_WORKSPACE, CAP_INTEGRATE_WORKSPACE,
    CAP_OBSERVE_DIRTY_BASE, CAP_SEAL_WORKSPACE, DEFAULT_MAKE_WORKTREE_ARTIFACTS,
};
pub use documents::handoff_route_fields;
pub use documents::{
    binding_id_for, isolated_workspace_upsert_mutation, read_isolated_workspace_doc,
    read_workspace_placement_doc, repository_placement_upsert_mutation,
    workspace_binding_upsert_mutation, workspace_cleanup_docs_mutation,
    workspace_placement_upsert_mutation, workspace_receipt_create_mutation, IsolatedWorkspaceDoc,
    MemoryWorkspaceDocuments, ProvisioningObservation, WorkspaceBindingDoc, WorkspaceDocuments,
    WorkspacePlacementDoc, WorkspaceProvenance, WorkspaceReceiptDoc,
};
pub use executor::cleanup::{execute_cleanup_workspace_plan, CleanupWorkspaceOutcome};
pub use executor::create::execute_create_workspace_plan;
pub use executor::create::prepare_workspace_reservation;
pub use executor::freeze::execute_freeze_workspace_base_plan;
pub use executor::integrate::{
    execute_integrate_workspace_plan, finalize_integrate_trunk, IntegrateWorkspaceOutcome,
};
pub use executor::seal::{execute_seal_workspace_plan, SealWorkspaceOutcome};
pub use executor::{
    workspace_host_path, CreateWorkspaceOutcome, HostExecuteError, HostExecutorContext,
    LogicalWorkspaceIdentity, RepositoryPlacementRef,
};
pub use instructions::{
    instruction_body_for_request, instruction_context_section, live_instruction_context_section,
    InstructionFile, InstructionManifest, DEFAULT_INSTRUCTION_PATHS,
};
pub use journal::{
    action_journal_prefix_legal, recover_running, retry_allowed, ActionJournalEntry,
    ActionJournalState,
};
pub use path_capability::WorkspacePathCapability;
pub use publication::flush_workspace_docs;
#[cfg(feature = "embedded-node")]
pub use quickstart::{provision_read_only_workspace, WorkspaceProvisioningSelection};
#[cfg(feature = "embedded-node")]
pub use runtime::cleanup_workspace;
#[cfg(feature = "embedded-node")]
pub use runtime::{
    integrate_on_integrator_success, materialize_workspace_binding, release_writer_binding,
    request_bindable, seal_on_writer_success, stamp_workspace_lineage, workspace_admission,
    writer_request_already_sealed_with_identity, WorkspaceAdmission,
};
pub use transition::{
    step_isolated_workspace, transition_workspace_lifecycle, WorkspaceLifecycleState,
    WorkspaceTransitionError,
};

#[cfg(feature = "embedded-node")]
pub use overlay::{
    frozen_instruction_manifest_from_overlay, request_workspace_cwd, require_under_ceiling,
    resolve_request_workspace_overlay_with_identity, workspace_authority_file_mode,
};
#[cfg(feature = "embedded-node")]
pub(crate) use overlay::{
    validate_request_workspace_input_with_identity, validate_unbound_request_workspace_input,
};

#[cfg(all(test, feature = "embedded-node"))]
pub(crate) use overlay::{
    bind_workspace_overlay, IsolatedWorkspaceRecord, WorkspaceBindInput, WorkspacePlacementRecord,
};

#[cfg(any(test, feature = "test-fixtures"))]
pub use binding::{admit_workspace_binding, new_binding, AdmitBinding, BindingWorkspace};
#[cfg(any(test, feature = "test-fixtures"))]
pub use documents::workspace_integrate_docs_mutation;
#[cfg(any(test, feature = "test-fixtures"))]
mod fixture;
#[cfg(any(test, feature = "test-fixtures"))]
pub use fixture::{
    bind_integrate, git, git_worktree_caps, init_test_repo, integrate_writer, seal_writer, Fixture,
};

#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "test-fixtures"))]
pub use overlay::overlay_tests::artifact_test_fixture;
#[cfg(any(test, feature = "test-fixtures"))]
pub use overlay::overlay_tests::ArtifactTestFixture;
