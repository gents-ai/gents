#[cfg(any(test, feature = "test-fixtures"))]
pub mod chat;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod chat;
mod graphql;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod manage;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod manage;

pub use chat::{SubmitRequestOptions, SubmittedRequest};
pub use manage::{
    ConfigEditorDocument, ConfigEditorRevision, apply_config_components_on,
    patch_config_components_on, prepare_access_review_task_on, read_backend_authentication_on,
    read_config_editor_on, save_backend_authentication_on, save_config_editor_on,
    select_agent_model_on, select_agent_tools_on, set_backend_rotation_on, set_default_agent_on,
    upsert_event_source_on, upsert_inference_backend_on, upsert_inference_profile_on,
    upsert_node_on, upsert_schedule_on, upsert_skill_on, upsert_task_on,
    upsert_tool_service_registry_on, upsert_tools_on, upsert_trigger_on,
};

pub use chat::{RequestSubmission, prepare_request_submission};
pub use manage::{apply_config_components_with_publication_on, upsert_agent_with_publication_on};
