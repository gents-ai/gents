use super::authority::{runtime_tool_ceiling, validate_ready_runtime};
use super::ensure_app_not_quitting;
use super::launch::{fail_managed_start, launch_managed_server, LaunchFailure, NativeLaunch};
use super::native::{
    ensure_launchable_here, launchable_native_service, native_service, run_native,
};
use super::native::{install_action, service_action};
use super::pairing::{pairing_is_ready, pairing_target, start_running_managed_pairing};
use super::port::{
    matching_external_server, observe_port_readiness, preflight_fresh_home_port, settle_home_port,
    user_status_signer, PortReadiness,
};
use super::preference::{
    load_bound_preference, refuse_renaming_home, save_confirmed_preference, start_authority,
};
use super::readiness::{
    managed_selection_outdated_message, wait_for_booting_managed_server, BootOutcome,
};
use super::start_wait::{begin_start_wait, finish_start_wait, LifecycleGuard};
use super::status::{emit_status, project_external_status, status_from};
use crate::state::{current_core, DesktopAppState};
use crate::types::{ManagedServerStartRequest, ManagedServerStatus};
use gents_desktop_core::preference::StoredManagedServer;
use gents_observe::client_runtime::{init_standard_local_runtime, DesktopInitOptions};
use gents_protocol::operations::service::ServiceLifecycleAction;
use gents_protocol::serve_lifecycle::outdated_runtime_message;
use gents_service::args::ServiceAction;
use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;
use tauri::{AppHandle, Runtime};

pub(super) async fn start_managed_server<'a, R>(
    app: &AppHandle<R>,
    request: ManagedServerStartRequest,
    state: &'a DesktopAppState,
    lifecycle: LifecycleGuard<'a>,
) -> Result<ManagedServerStatus, BridgeError>
where
    R: Runtime,
{
    ensure_app_not_quitting(state)?;
    let node_name = request.node_name.trim();
    if node_name.is_empty() {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "nodeName is required",
        ));
    }
    let node_home = state.policy.node_home.clone().ok_or_else(|| {
        BridgeError::new(
            BridgeErrorCode::Unsupported,
            "managed server requires a local node home",
        )
    })?;
    let stored = load_bound_preference(state).await?;
    let authority = start_authority(
        request.tool_ceiling,
        request.tool_root.as_deref(),
        stored.as_ref(),
    )?;
    refuse_renaming_home(
        &node_home,
        node_name,
        super::reset::unfinished_local_setup(state, Some(&node_home)).await,
    )
    .await?;
    gents_store::local::home::ensure_home_identity_can_serve(&node_home).map_err(|error| {
        BridgeError::untyped(gents_protocol::error_chain::ErrorChain(&error).to_string())
    })?;

    let service = native_service(app, state)?;
    let managed_selection = run_native(service, |service| {
        gents_service::lifecycle::admit(&service, ServiceLifecycleAction::Start)?;
        service.has_managed_executable()
    })
    .await?;
    let mut carried_wait = None;
    let mut replace_loaded_job = false;
    let reader = user_status_signer(state).await;
    let (ready, initial_enabled, _lifecycle) =
        match matching_external_server(&node_home, reader.as_ref()).await? {
            Some(external) => (Some(external), false, lifecycle),
            None => {
                ensure_launchable_here(app, state)?;
                let outdated = match observe_port_readiness(&node_home, reader.as_ref()).await? {
                    PortReadiness::Outdated { version } => Some(version),
                    _ => None,
                };
                let initial_native =
                    run_native(native_service(app, state)?, |service| service.status()).await?;
                if let (Some(version), false) = (&outdated, initial_native.job_loaded) {
                    return Err(BridgeError::untyped(outdated_runtime_message(
                        version.as_deref(),
                    )));
                }
                let enabled = initial_native.enabled;
                if managed_selection && outdated.is_some() {
                    return Err(BridgeError::new(
                        BridgeErrorCode::Unsupported,
                        managed_selection_outdated_message(),
                    ));
                }
                replace_loaded_job = !managed_selection
                    && (outdated.is_some()
                        || (initial_native.job_loaded && !initial_native.installed)
                        || (initial_native.job_loaded
                            && !initial_native.running
                            && run_native(native_service(app, state)?, |service| {
                                Ok(service.last_exit()?.is_some()
                                    || service.installed_executable_differs()?)
                            })
                            .await
                            .unwrap_or(false)));
                if initial_native.is_active_or_transitioning()
                    && !initial_native.requires_approval
                    && !replace_loaded_job
                {
                    match wait_for_booting_managed_server(app, state, &node_home, lifecycle).await?
                    {
                        BootOutcome::Ready(ready, lifecycle) => (Some(ready), enabled, lifecycle),
                        BootOutcome::NeedsLaunch(lifecycle, wait) => {
                            carried_wait = Some(wait);
                            (None, enabled, lifecycle)
                        }
                    }
                } else {
                    (None, enabled, lifecycle)
                }
            }
        };
    if let Some(external) = ready {
        let native = run_native(native_service(app, state)?, |service| service.status()).await?;
        let mut external = project_external_status(external, &native);
        if external.effective_tool_ceiling != Some(authority.tool_ceiling)
            || external.effective_tool_root.as_deref()
                != authority
                    .tool_root
                    .as_ref()
                    .map(|path| path.to_string_lossy())
                    .as_deref()
        {
            return Err(BridgeError::new(
                BridgeErrorCode::InvalidArgument,
                "The existing managed runtime does not match the reviewed root and authority.",
            ));
        }
        if let (Some(core), Some(target)) = (current_core(state), pairing_target(&external)) {
            core.refresh_local_runtime(&node_home, &target.node_name)
                .await
                .map_err(|error| BridgeError::untyped(error.to_string()))?;
        }
        maybe_recycle_pack_services_on_launch(state, &external).await;
        external.pairing_ready = pairing_is_ready(state, external.node_did.as_deref()).await;
        reconnect_started_runtime(state, &external).await;
        return Ok(external);
    }
    let lifecycle = _lifecycle;

    let token = match carried_wait {
        Some(wait) => wait,
        None => begin_start_wait(state).await,
    };
    emit_status(app, state).await;

    let provisioned: anyhow::Result<()> = async {
        if managed_selection {
            return Ok(());
        }
        if replace_loaded_job {
            run_native(native_service(app, state)?, |service| {
                service_action(&service, ServiceAction::Stop { keep_enabled: true })
            })
            .await?;
        }
        run_native(native_service(app, state)?, |service| {
            service.ensure_may_change()
        })
        .await?;
        if gents_service::server_host::initialized_home(&node_home) {
            settle_home_port(&node_home, user_status_signer(state).await.as_ref()).await?;
        } else {
            preflight_fresh_home_port(&node_home, user_status_signer(state).await.as_ref()).await?;
        }
        super::super::desktop_op::ensure_standard_home(
            app,
            state,
            super::super::desktop_op::StandardHomeOptions {
                home: node_home.clone(),
                desktop_root: state.policy.desktop_paths.root().to_path_buf(),
                node_name: node_name.to_string(),
                tool_ceiling: runtime_tool_ceiling(authority.tool_ceiling),
                tool_root: authority.tool_root.clone(),
                store_key_custody: state.policy.store_key_custody,
                default_packs: true,
                registry: state.policy.registry.clone(),
            },
        )
        .await?;
        let (tool_ceiling, tool_root) = authority.stored();
        save_confirmed_preference(
            state,
            &node_home,
            &StoredManagedServer {
                node_name: node_name.to_string(),
                tool_ceiling: Some(tool_ceiling),
                tool_root,
                reviewed_for: None,
            },
        )
        .await?;
        settle_home_port(&node_home, user_status_signer(state).await.as_ref()).await?;
        run_native(launchable_native_service(app, state)?, |service| {
            service_action(&service, install_action())
        })
        .await?;
        Ok(())
    }
    .await;
    let launched = match provisioned {
        Ok(()) => {
            let launch = NativeLaunch {
                app,
                state,
                node_home: &node_home,
                enable_at_login: false,
            };
            match launch_managed_server(state, &token, lifecycle, &launch).await {
                Ok((ready, lifecycle)) => {
                    let initialized: anyhow::Result<()> = async {
                        validate_ready_runtime(&ready, &authority, &node_home)?;
                        if current_core(state).is_none() {
                            init_standard_local_runtime(DesktopInitOptions {
                                node_home: node_home.clone(),
                                desktop_paths: state.policy.desktop_paths.clone(),
                                label: node_name.to_string(),
                            })
                            .await?;
                        }
                        Ok(())
                    }
                    .await;
                    initialized.map_err(|error| LaunchFailure {
                        error: error.into(),
                        attempted_start: true,
                        preserve_runtime: false,
                        lifecycle: Some(lifecycle),
                    })
                }
                Err(failure) => Err(failure),
            }
        }
        Err(error) => Err(LaunchFailure {
            error: error.into(),
            attempted_start: false,
            preserve_runtime: false,
            lifecycle: Some(lifecycle),
        }),
    };

    match launched {
        Ok(lifecycle) => {
            finish_start_wait(state, &token).await;
            state.pack_services_recycle_state.store(
                crate::state::PACK_SERVICE_RECYCLE_DONE,
                std::sync::atomic::Ordering::Release,
            );
            state.managed_server.lock().await.incompatible_store = None;
            lifecycle
        }
        Err(failure) => {
            return Err(fail_managed_start(
                app,
                state,
                &token,
                &node_home,
                initial_enabled,
                failure,
            )
            .await)
        }
    };

    emit_status(app, state).await;
    if let Some(core) = current_core(state) {
        start_running_managed_pairing(state, core).await;
    }
    let stored = load_bound_preference(state).await?;
    let native = run_native(native_service(app, state)?, |service| service.status()).await?;
    let mut status = if let Some(external) =
        matching_external_server(&node_home, user_status_signer(state).await.as_ref()).await?
    {
        project_external_status(external, &native)
    } else {
        let managed = state.managed_server.lock().await;
        status_from(&managed, stored.as_ref(), Some(&native), None, None)
    };
    status.pairing_ready = pairing_is_ready(state, status.node_did.as_deref()).await;
    reconnect_started_runtime(state, &status).await;
    Ok(status)
}

pub(super) async fn maybe_recycle_pack_services_on_launch(
    state: &DesktopAppState,
    status: &ManagedServerStatus,
) {
    use crate::state::{
        PACK_SERVICE_RECYCLE_DONE, PACK_SERVICE_RECYCLE_IN_FLIGHT, PACK_SERVICE_RECYCLE_PENDING,
    };
    use crate::types::ManagedServerState;
    use gents_service::runtime_control::PackServiceRecycleOutcome;
    use std::sync::atomic::Ordering;

    if status.state != ManagedServerState::Running
        || state.pack_services_recycle_state.load(Ordering::Acquire) != PACK_SERVICE_RECYCLE_PENDING
    {
        return;
    }
    let (Some(graphql), Some(node_did)) = (status.graphql.as_deref(), status.node_did.as_deref())
    else {
        return;
    };
    let Ok(endpoint) = url::Url::parse(graphql) else {
        return;
    };
    let Some(signer) = user_status_signer(state).await else {
        return;
    };
    if state
        .pack_services_recycle_state
        .compare_exchange(
            PACK_SERVICE_RECYCLE_PENDING,
            PACK_SERVICE_RECYCLE_IN_FLIGHT,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        return;
    }
    let recycle_state = std::sync::Arc::clone(&state.pack_services_recycle_state);
    let recycle_attempts = std::sync::Arc::clone(&state.pack_services_recycle_attempts);
    let node_did = node_did.to_owned();
    tauri::async_runtime::spawn(async move {
        use gents_protocol::serve_lifecycle::preparation::RuntimePreparationRefusal;
        use gents_service::runtime_control::ControlFailure;

        const MAX_TRANSIENT_RECYCLE_ATTEMPTS: u8 = 3;

        struct RecycleAttemptGuard {
            state: std::sync::Arc<std::sync::atomic::AtomicU8>,
            disarmed: bool,
        }

        impl Drop for RecycleAttemptGuard {
            fn drop(&mut self) {
                if !self.disarmed {
                    let _ = self.state.compare_exchange(
                        PACK_SERVICE_RECYCLE_IN_FLIGHT,
                        PACK_SERVICE_RECYCLE_PENDING,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
            }
        }

        let mut guard = RecycleAttemptGuard {
            state: std::sync::Arc::clone(&recycle_state),
            disarmed: false,
        };
        match gents_service::runtime_control::recycle_pack_services(
            &endpoint, &node_did, &signer, None,
        )
        .await
        {
            Ok(PackServiceRecycleOutcome::Recycled | PackServiceRecycleOutcome::Unsupported) => {
                recycle_state.store(PACK_SERVICE_RECYCLE_DONE, Ordering::Release);
                guard.disarmed = true;
            }
            Ok(PackServiceRecycleOutcome::NotReady) => {}
            Err(error) => {
                let terminal = matches!(
                    error.reason(),
                    Some(
                        RuntimePreparationRefusal::Credentials
                            | RuntimePreparationRefusal::InvalidHome
                            | RuntimePreparationRefusal::Unsupported
                    )
                ) || matches!(error, ControlFailure::Authorization(_));
                let attempts = recycle_attempts.fetch_add(1, Ordering::AcqRel) + 1;
                if terminal || attempts >= MAX_TRANSIENT_RECYCLE_ATTEMPTS {
                    let _ = recycle_state.compare_exchange(
                        PACK_SERVICE_RECYCLE_IN_FLIGHT,
                        PACK_SERVICE_RECYCLE_DONE,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    guard.disarmed = true;
                }
                tracing::warn!(
                    %error,
                    attempts,
                    terminal,
                    "pack service recycle on desktop reconnect did not complete"
                );
            }
        }
    });
}

pub(super) async fn reconnect_started_runtime(
    state: &DesktopAppState,
    status: &ManagedServerStatus,
) {
    if let (Some(core), Some(node_did)) = (current_core(state), status.node_did.as_deref()) {
        core.request_runtime_reconnect(Some(node_did)).await;
    }
}
