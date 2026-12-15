pub use gents_observe::client_operations::{
    apply_config_components_on, apply_config_components_with_publication_on,
    delete_agent_context_on, delete_agent_on, delete_event_source_on, delete_inference_backend_on,
    delete_inference_profile_on, delete_schedule_on, delete_skill_on, delete_task_on,
    delete_tool_service_registry_on, delete_tools_on, delete_trigger_on,
    patch_config_components_on, prepare_access_review_task_on, prepare_request_submission,
    read_backend_authentication_on, read_config_editor_on, save_backend_authentication_on,
    save_config_editor_on, select_agent_model_on, set_backend_rotation_on, set_default_agent_on,
    upsert_agent_with_publication_on, upsert_event_source_on, upsert_inference_backend_on,
    upsert_inference_profile_on, upsert_node_on, upsert_schedule_on, upsert_skill_on,
    upsert_task_on, upsert_tool_service_registry_on, upsert_tools_on, upsert_trigger_on,
    ConfigEditorDocument, ConfigEditorRevision, RequestSubmission, SubmitRequestOptions,
    SubmittedRequest,
};

#[cfg(test)]
#[path = "chat/request/tests.rs"]
mod chat_request_tests;

#[cfg(test)]
mod manage;
