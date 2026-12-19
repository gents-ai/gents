use std::future::Future;
use std::sync::Arc;

use gents_protocol::agent_identity::AgentIdentityBinding;
use gents_protocol::desktop_op::DesktopOpRequest;
use gents_protocol::operations::skill::SkillFileView;
use tauri::{AppHandle, Runtime, State};

use gents_store::client_error::BridgeError;

use super::emit_config_update_and_snapshot;
use crate::client_runtime::ClientRuntime;
use crate::commands::{
    delete_agent_config, delete_backend_config, delete_context_config,
    delete_inference_profile_config, delete_schedule_config, delete_skill_config,
    delete_task_config, delete_tool_service_config, delete_tools_config, delete_trigger_config,
    save_agent_config, save_backend_config, save_inference_profile_config, save_node_config,
    save_skill_config, save_tool_service_config, save_tools_config, set_backend_rotation_config,
    set_default_agent, test_tool_service_config,
};
use crate::runtime_setup::run_bridge_on_edge;
use crate::state::{current_core, DesktopAppState};
use crate::types::{
    AgentDeleteRequest, AgentSaveRequest, BackendDeleteRequest, BackendRotationSetRequest,
    BackendSaveRequest, ContextDeleteRequest, DefaultAgentSetRequest, DesktopClientSnapshot,
    InferenceProfileDeleteRequest, InferenceProfileSaveRequest, NodeConfigSaveRequest,
    ScheduleDeleteRequest, SkillDeleteRequest, SkillFileReadRequest, SkillSaveRequest,
    TaskDeleteRequest, ToolServiceDeleteRequest, ToolServiceSaveRequest, ToolServiceTestRequest,
    ToolServiceTestResult, ToolsDeleteRequest, ToolsSaveRequest, TriggerDeleteRequest,
};

async fn mutate_and_snapshot_with_warnings<R, F, Fut>(
    app: &AppHandle<R>,
    state: &State<'_, DesktopAppState>,
    mutate: F,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
    F: FnOnce(Arc<ClientRuntime>) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<Vec<String>>> + Send + 'static,
{
    let Some(core) = current_core(state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    let run_core = Arc::clone(&core);
    let warnings = run_bridge_on_edge(async move {
        mutate(run_core)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await?;
    let mut snapshot = emit_config_update_and_snapshot(app, &core, state).await?;
    snapshot.warnings = (!warnings.is_empty()).then_some(warnings);
    Ok(snapshot)
}

async fn mutate_and_snapshot<R, F, Fut>(
    app: &AppHandle<R>,
    state: &State<'_, DesktopAppState>,
    mutate: F,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
    F: FnOnce(Arc<ClientRuntime>) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    mutate_and_snapshot_with_warnings(app, state, |core| async move {
        mutate(core).await?;
        Ok(Vec::new())
    })
    .await
}

#[tauri::command]
pub async fn desktop_node_config_save<R>(
    app: AppHandle<R>,
    request: NodeConfigSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        save_node_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_default_agent_set<R>(
    app: AppHandle<R>,
    request: DefaultAgentSetRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        set_default_agent(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_agent_save<R>(
    app: AppHandle<R>,
    request: AgentSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        save_agent_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_skill_save<R>(
    app: AppHandle<R>,
    request: SkillSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        save_skill_config(core.as_ref(), request).await
    })
    .await
}

/// Reads a skill file the person picked on this computer; nothing is saved.
#[tauri::command]
pub async fn desktop_skill_file_read<R>(
    app: AppHandle<R>,
    request: SkillFileReadRequest,
    state: State<'_, DesktopAppState>,
) -> Result<SkillFileView, BridgeError>
where
    R: Runtime,
{
    super::desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::SkillFileRead {
            contents: request.contents,
        },
    )
    .await
}

#[tauri::command]
pub async fn desktop_skill_delete<R>(
    app: AppHandle<R>,
    request: SkillDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_skill_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_backend_save<R>(
    app: AppHandle<R>,
    request: BackendSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        save_backend_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_backend_rotation_set<R>(
    app: AppHandle<R>,
    request: BackendRotationSetRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        set_backend_rotation_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_inference_profile_save<R>(
    app: AppHandle<R>,
    request: InferenceProfileSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot_with_warnings(&app, &state, |core| async move {
        save_inference_profile_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_tools_save<R>(
    app: AppHandle<R>,
    request: ToolsSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        save_tools_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_tool_service_save<R>(
    app: AppHandle<R>,
    request: ToolServiceSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        save_tool_service_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_tool_service_test(
    request: ToolServiceTestRequest,
    state: State<'_, DesktopAppState>,
) -> Result<ToolServiceTestResult, BridgeError> {
    let _ = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    let edge = crate::runtime_setup::desktop_edge().clone();
    run_bridge_on_edge(async move {
        test_tool_service_config(edge, request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}

#[tauri::command]
pub async fn desktop_task_delete<R>(
    app: AppHandle<R>,
    request: TaskDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_task_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_schedule_delete<R>(
    app: AppHandle<R>,
    request: ScheduleDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_schedule_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_trigger_delete<R>(
    app: AppHandle<R>,
    request: TriggerDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_trigger_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_backend_delete<R>(
    app: AppHandle<R>,
    request: BackendDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_backend_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_inference_profile_delete<R>(
    app: AppHandle<R>,
    request: InferenceProfileDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_inference_profile_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_tools_delete<R>(
    app: AppHandle<R>,
    request: ToolsDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_tools_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_tool_service_delete<R>(
    app: AppHandle<R>,
    request: ToolServiceDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_tool_service_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_agent_delete<R>(
    app: AppHandle<R>,
    request: AgentDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_agent_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_context_delete<R>(
    app: AppHandle<R>,
    request: ContextDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        delete_context_config(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_config_components_apply<R>(
    app: AppHandle<R>,
    request: crate::types::ConfigComponentsApplyRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot_with_warnings(&app, &state, |core| async move {
        crate::commands::apply_config_components(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_config_components_patch<R>(
    app: AppHandle<R>,
    request: crate::types::ConfigComponentsPatchRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    mutate_and_snapshot(&app, &state, |core| async move {
        crate::commands::patch_config_components(core.as_ref(), request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_agent_identity_provision(
    node_did: String,
    state: State<'_, DesktopAppState>,
) -> Result<AgentIdentityBinding, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop client is not running"))?;
    run_bridge_on_edge(async move {
        core.provision_agent_identity(&node_did)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await
}
