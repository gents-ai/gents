use std::sync::Arc;

use tauri::{AppHandle, Emitter, Runtime, State};

use gents_store::client_error::BridgeError;

use super::emit_config_update_and_snapshot;
use crate::commands::{
    delete_event_source_config, run_schedule_config, run_task_config, save_event_source_config,
    save_schedule_config, save_task_config, save_trigger_config,
};
use crate::runtime_setup::run_bridge_on_edge;
use crate::state::{current_core, DesktopAppState};
use crate::types::{
    ClientUpdateEvent, DesktopClientSnapshot, EventSourceDeleteRequest, EventSourceSaveRequest,
    ScheduleRunRequest, ScheduleSaveRequest, TaskRunRequest, TaskRunResult, TaskSaveRequest,
    TriggerSaveRequest,
};

#[tauri::command]
pub async fn desktop_task_save<R>(
    app: AppHandle<R>,
    request: TaskSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    let run_core = Arc::clone(&core);
    run_bridge_on_edge(async move {
        save_task_config(run_core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await?;
    emit_config_update_and_snapshot(&app, &core, &state).await
}

#[tauri::command]
pub async fn desktop_schedule_save<R>(
    app: AppHandle<R>,
    request: ScheduleSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    let run_core = Arc::clone(&core);
    run_bridge_on_edge(async move {
        save_schedule_config(run_core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await?;
    emit_config_update_and_snapshot(&app, &core, &state).await
}

#[tauri::command]
pub async fn desktop_schedule_run<R>(
    app: AppHandle<R>,
    window: tauri::WebviewWindow<R>,
    mut request: ScheduleRunRequest,
    state: State<'_, DesktopAppState>,
) -> Result<TaskRunResult, BridgeError>
where
    R: Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    request.node_did = state.window_command_node(window.label(), request.node_did.as_deref());

    let result = run_bridge_on_edge(async move {
        run_schedule_config(core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await?;
    let _ = app.emit(
        "desktop://client-updated",
        ClientUpdateEvent::coarse("config"),
    );
    Ok(result)
}

#[tauri::command]
pub async fn desktop_trigger_save<R>(
    app: AppHandle<R>,
    request: TriggerSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    let run_core = Arc::clone(&core);
    run_bridge_on_edge(async move {
        save_trigger_config(run_core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await?;
    emit_config_update_and_snapshot(&app, &core, &state).await
}

#[tauri::command]
pub async fn desktop_task_run<R>(
    app: AppHandle<R>,
    window: tauri::WebviewWindow<R>,
    mut request: TaskRunRequest,
    state: State<'_, DesktopAppState>,
) -> Result<TaskRunResult, BridgeError>
where
    R: Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    request.node_did = state.window_command_node(window.label(), request.node_did.as_deref());

    let result = run_bridge_on_edge(async move {
        run_task_config(core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await?;
    let _ = app.emit(
        "desktop://client-updated",
        ClientUpdateEvent::coarse("config"),
    );
    Ok(result)
}

#[tauri::command]
pub async fn desktop_event_source_save<R>(
    app: AppHandle<R>,
    request: EventSourceSaveRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    let run_core = Arc::clone(&core);
    run_bridge_on_edge(async move {
        save_event_source_config(run_core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await?;
    emit_config_update_and_snapshot(&app, &core, &state).await
}

#[tauri::command]
pub async fn desktop_event_source_delete<R>(
    app: AppHandle<R>,
    request: EventSourceDeleteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<DesktopClientSnapshot, BridgeError>
where
    R: Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    let run_core = Arc::clone(&core);
    run_bridge_on_edge(async move {
        delete_event_source_config(run_core.as_ref(), request)
            .await
            .map_err(BridgeError::classify_transport_error)
    })
    .await?;
    emit_config_update_and_snapshot(&app, &core, &state).await
}
