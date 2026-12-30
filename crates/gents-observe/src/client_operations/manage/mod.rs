#[cfg(any(test, feature = "test-fixtures"))]
pub mod behavior;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod behavior;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod inference;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod inference;
mod owner_tools;
pub use owner_tools::select_agent_tools_on;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod principal;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod principal;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod profile;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod profile;
mod skill;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod task;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod task;
mod tools;

use anyhow::Result;
use gents_documents::apply_desired_state_plan;
use gents_documents::DesiredStateApplyPlan;
use gents_store::config_client::ConfigAccess;

pub async fn apply_plan(
    access: &ConfigAccess,
    operation: &'static str,
    plan: DesiredStateApplyPlan,
) -> Result<()> {
    let _enrollment_gate = if plan.may_change_agent_reach() {
        Some(gents_store::identity::lock_client_access_gate_for_access(access).await)
    } else {
        None
    };
    access
        .transact_write(operation, |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await?;
                Ok(())
            })
        })
        .await
}

#[cfg(any(test, feature = "test-fixtures"))]
pub use behavior::upsert_agent_on;
pub use behavior::upsert_agent_with_publication_on;
pub use inference::upsert_inference_backend_on;
#[cfg(any(test, feature = "test-fixtures"))]
pub use principal::apply_config_components;
pub use principal::apply_config_components_with_publication_on;
pub use principal::{
    apply_config_components_on, patch_config_components_on, read_backend_authentication_on,
    read_config_editor_on, save_backend_authentication_on, save_config_editor_on,
    set_backend_rotation_on, set_default_agent_on, upsert_node_on, ConfigEditorDocument,
    ConfigEditorRevision,
};
pub use profile::{select_agent_model_on, upsert_inference_profile_on};
pub use skill::upsert_skill_on;
pub use task::{
    prepare_access_review_task_on, upsert_event_source_on, upsert_schedule_on, upsert_task_on,
    upsert_trigger_on,
};
pub use tools::{upsert_tool_service_registry_on, upsert_tools_on};
