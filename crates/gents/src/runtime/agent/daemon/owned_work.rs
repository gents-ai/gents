use std::path::PathBuf;

use anyhow::Result;

use super::terminal::request_failure_reason;
use super::{
    managed_agent_access, AgentDaemon, HandleRequestOutcome, RequestInterruptionSource,
    ShutdownDrainFailure,
};
use gents_observe::observe::runtime_trace::{
    record_current_failure_class, record_current_request_outcome,
};
use gents_protocol::row::AgentRequest;
use gents_session::request::lifecycle::RequestLifecycle;
use gents_session::request::streaming::DefraStreamWriter;

impl AgentDaemon {
    pub(super) async fn prepare_task_hooks(
        &self,
        request: &AgentRequest,
        resumed_from_backend: bool,
    ) -> Result<(
        Vec<gents_documents::TaskHook>,
        PathBuf,
        Option<gents_tools::task_hooks::TaskHookRecordHandle>,
        bool,
        Option<Vec<gents_tools::task_hooks::HookAttempt>>,
    )> {
        let access =
            managed_agent_access(&self.node, &self.agent_config, &self.agent_config.agent_did)?;
        let (hooks, task_owned) =
            gents_tools::task_hooks::resolve_request_task_hooks(&access, request).await?;
        if resumed_from_backend && task_owned {
            let (record, handle, before) = self
                .background_execution_registry
                .task_hook_records()
                .resume(&request.doc_id, &request.request_id, &request.node_did)
                .await?;
            if !record.hooks.is_empty() {
                anyhow::ensure!(
                    self.tool_config.permits_host_bash_write(),
                    "task hooks require host.bash write access"
                );
                anyhow::ensure!(
                    record.cwd.is_absolute(),
                    "task hooks require an admitted absolute host root"
                );
            }
            if let Some(guard) = &record.root_guard {
                guard
                    .validate(&self.node, self.agent_config.agent_identity.as_ref())
                    .await?;
            }
            return Ok((record.hooks, record.cwd, Some(handle), true, Some(before)));
        }
        if hooks.is_empty() && !task_owned {
            return Ok((hooks, PathBuf::new(), None, task_owned, None));
        }
        anyhow::ensure!(
            request.agent_did == self.agent_config.agent_did,
            "task hook request does not belong to the selected Agent"
        );
        let host_bash_write = self.tool_config.permits_host_bash_write();
        let cwd = if hooks.is_empty() {
            PathBuf::new()
        } else {
            anyhow::ensure!(host_bash_write, "task hooks require host.bash write access");
            self.task_hook_cwd().await?
        };
        let record = self
            .background_execution_registry
            .task_hook_records()
            .begin(gents_tools::task_hooks::TaskHookRecord {
                request_doc_id: request.doc_id.clone(),
                request_id: request.request_id.clone(),
                node_did: request.node_did.clone(),
                agent_did: self.agent_config.agent_did.clone(),
                cwd: cwd.clone(),
                host_bash_write,
                root_guard: self.root_execution_guard.clone(),
                hooks: hooks.clone(),
                attempts: Vec::new(),
            })?;
        Ok((hooks, cwd, Some(record), task_owned, None))
    }

    /// Task hooks run only from an admitted host root; never fall back to the
    /// daemon process's working directory.
    async fn task_hook_cwd(&self) -> Result<PathBuf> {
        if let Some(guard) = &self.root_execution_guard {
            guard
                .validate(&self.node, self.agent_config.agent_identity.as_ref())
                .await?;
            let root = guard.selected_root.clone().ok_or_else(|| {
                anyhow::anyhow!(
                    "task hooks require an admitted host workspace root; refusing to fall back to the daemon working directory"
                )
            })?;
            anyhow::ensure!(
                root.is_absolute(),
                "task hooks require an admitted absolute host root"
            );
            return Ok(root);
        }
        if let Some(root) = self
            .tool_config
            .host_tools()
            .write_root()
            .or_else(|| self.tool_config.host_tools().bash_write_root())
        {
            anyhow::ensure!(
                root.is_absolute(),
                "task hooks require an admitted absolute host root"
            );
            return Ok(root.to_path_buf());
        }
        anyhow::bail!(
            "task hooks require an admitted host workspace root; refusing to fall back to the daemon working directory"
        )
    }

    /// Runs the owned work and its workspace completion; terminalization stays
    /// with the caller so the task-hook after-phases can gate it.
    pub(super) async fn observe_owned_work(
        &mut self,
        lifecycle: &mut RequestLifecycle,
        stream_writer: &DefraStreamWriter,
        request: &AgentRequest,
        scope: OwnedWorkScope<'_>,
    ) -> OwnedWorkOutcome {
        use gents_tools::task_hooks::TaskAgentResult;

        let OwnedWorkScope {
            shutdown,
            interrupt_rx,
            hook_record,
            worker,
        } = scope;

        // Erased so the agent loop's `Send` proof restarts here: through the
        // request, inference, tool-call and store futures the inline proof
        // sits at the trait solver's recursion limit.
        let work: std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<HandleRequestOutcome>> + Send + '_>,
        > = Box::pin(self.handle_request(
            lifecycle,
            stream_writer,
            shutdown,
            interrupt_rx.clone(),
            worker,
        ));
        let result = work.await;

        match result {
            Ok(HandleRequestOutcome::Completed) => {
                record_current_request_outcome("completed");
                if lifecycle.natural_finish_completed() {
                    return OwnedWorkOutcome::observed(TaskAgentResult::Success, None, false);
                }
                if let Err(error) = lifecycle.validate_owned_execution().await {
                    tracing::warn!(request_id = %request.request_id, %error, "stopping workspace completion after execution ownership loss");
                    return OwnedWorkOutcome::OwnershipLost;
                }
                if let Err(error) = gents_session::workspace::seal_on_writer_success(
                    &self.node,
                    self.agent_config.agent_identity.as_ref(),
                    request,
                    self.operator_tool_root.as_deref(),
                )
                .await
                {
                    record_current_failure_class(&error);
                    tracing::error!(
                        request_id = %request.request_id,
                        error = %gents_protocol::failure_text::BoundedErrorChain(error.as_ref()),
                        "failed to seal workspace after writer success"
                    );
                    return OwnedWorkOutcome::observed(
                        TaskAgentResult::Failure,
                        Some(request_failure_reason(&error)),
                        true,
                    );
                }
                if let Err(error) = lifecycle.validate_owned_execution().await {
                    tracing::warn!(request_id = %request.request_id, %error, "stopping workspace integration after execution ownership loss");
                    return OwnedWorkOutcome::OwnershipLost;
                }
                if let Err(error) = gents_session::workspace::integrate_on_integrator_success(
                    &self.node,
                    self.agent_config.agent_identity.as_ref(),
                    request,
                    self.operator_tool_root.as_deref(),
                )
                .await
                {
                    record_current_failure_class(&error);
                    tracing::error!(
                        request_id = %request.request_id,
                        error = %gents_protocol::failure_text::BoundedErrorChain(error.as_ref()),
                        "failed to integrate workspace after integrator success"
                    );
                    // Keep the Active Integrate binding so a retry can observe
                    // the pending commit-tree and write the durable receipt.
                    return OwnedWorkOutcome::observed(
                        TaskAgentResult::Failure,
                        Some(request_failure_reason(&error)),
                        false,
                    );
                }
                OwnedWorkOutcome::observed(TaskAgentResult::Success, None, false)
            }
            // The owned loop returns this only with an interrupt latch present.
            Ok(HandleRequestOutcome::Interrupted(source)) => OwnedWorkOutcome::Interrupted(source),
            Ok(HandleRequestOutcome::BackendUnavailable(error)) => {
                self.settle_non_completing_work(
                    SettlementContext {
                        lifecycle,
                        stream_writer,
                        request,
                        hook_record,
                        interrupt_rx: &interrupt_rx,
                    },
                    error,
                    OwnedWorkFailure::BackendUnavailable,
                    false,
                )
                .await
            }
            Ok(HandleRequestOutcome::ConfigurationUnavailable(error)) => {
                self.settle_non_completing_work(
                    SettlementContext {
                        lifecycle,
                        stream_writer,
                        request,
                        hook_record,
                        interrupt_rx: &interrupt_rx,
                    },
                    error,
                    OwnedWorkFailure::ConfigurationUnavailable,
                    false,
                )
                .await
            }
            Ok(HandleRequestOutcome::StoreUnavailable(error)) => {
                self.settle_non_completing_work(
                    SettlementContext {
                        lifecycle,
                        stream_writer,
                        request,
                        hook_record,
                        interrupt_rx: &interrupt_rx,
                    },
                    error,
                    OwnedWorkFailure::TransientStore,
                    false,
                )
                .await
            }
            Ok(HandleRequestOutcome::Shutdown(error)) => {
                self.settle_non_completing_work(
                    SettlementContext {
                        lifecycle,
                        stream_writer,
                        request,
                        hook_record,
                        interrupt_rx: &interrupt_rx,
                    },
                    error,
                    OwnedWorkFailure::GracefulShutdown,
                    false,
                )
                .await
            }
            Ok(HandleRequestOutcome::FailedAfterResponse(error)) => {
                let failure = classify_error_failure(&error);
                self.settle_non_completing_work(
                    SettlementContext {
                        lifecycle,
                        stream_writer,
                        request,
                        hook_record,
                        interrupt_rx: &interrupt_rx,
                    },
                    error,
                    failure,
                    true,
                )
                .await
            }
            Err(error) => {
                let failure = classify_error_failure(&error);
                self.settle_non_completing_work(
                    SettlementContext {
                        lifecycle,
                        stream_writer,
                        request,
                        hook_record,
                        interrupt_rx: &interrupt_rx,
                    },
                    error,
                    failure,
                    false,
                )
                .await
            }
        }
    }

    async fn settle_non_completing_work(
        &self,
        ctx: SettlementContext<'_>,
        error: anyhow::Error,
        failure: OwnedWorkFailure,
        after_response: bool,
    ) -> OwnedWorkOutcome {
        use gents_session::request::lifecycle::WaitKind;
        use gents_tools::task_hooks::TaskAgentResult;

        let shutdown_drain_failed = ShutdownDrainFailure::occurs_in(&error);
        let ownership_lost = if shutdown_drain_failed {
            false
        } else {
            lost_execution_ownership(ctx.lifecycle, &error).await
        };
        match owned_work_failure_action(shutdown_drain_failed, ownership_lost, failure) {
            OwnedWorkAction::DrainFailed => {
                record_current_request_outcome("shutdown_drain_failed");
                record_current_failure_class(&error);
                tracing::error!(
                    agent_did = %self.agent_config.agent_did,
                    request_id = %ctx.request.request_id,
                    error = %gents_protocol::failure_text::BoundedErrorChain(error.as_ref()),
                    "graceful shutdown could not confirm provider output retention; leaving durable execution for recovery"
                );
                OwnedWorkOutcome::DrainFailed(error)
            }
            OwnedWorkAction::OwnershipLost => {
                tracing::warn!(request_id = %ctx.request.request_id, %error, "request work stopped after execution ownership loss");
                OwnedWorkOutcome::OwnershipLost
            }
            OwnedWorkAction::ParkBackend => {
                self.park_owned_work(ctx, &error, WaitKind::Backend).await
            }
            OwnedWorkAction::ParkConfiguration => {
                self.park_owned_work(ctx, &error, WaitKind::Configuration)
                    .await
            }
            OwnedWorkAction::ParkStore => self.park_owned_work(ctx, &error, WaitKind::Store).await,
            OwnedWorkAction::ParkShutdown => {
                self.park_owned_work(ctx, &error, WaitKind::Shutdown).await
            }
            OwnedWorkAction::Fail => {
                record_current_request_outcome(if after_response {
                    "failed_after_response"
                } else {
                    "failed"
                });
                record_current_failure_class(&error);
                tracing::error!(
                    agent_did = %self.agent_config.agent_did,
                    request_id = %ctx.request.request_id,
                    error = %gents_protocol::failure_text::BoundedErrorChain(error.as_ref()),
                    "{}",
                    if after_response {
                        "request failed after response started"
                    } else {
                        "request handling failed"
                    }
                );
                OwnedWorkOutcome::observed(
                    TaskAgentResult::Failure,
                    Some(request_failure_reason(&error)),
                    true,
                )
            }
        }
    }

    async fn park_owned_work(
        &self,
        ctx: SettlementContext<'_>,
        error: &anyhow::Error,
        wait_kind: gents_session::request::lifecycle::WaitKind,
    ) -> OwnedWorkOutcome {
        use gents_session::request::lifecycle::{LocalLifecycleState, WaitKind};
        use gents_tools::task_hooks::TaskAgentResult;

        if wait_kind == WaitKind::Store {
            tracing::warn!(
                agent_did = %self.agent_config.agent_did,
                request_id = %ctx.request.request_id,
                error = %gents_protocol::failure_text::BoundedErrorChain(error.as_ref()),
                "transient store failure during request execution; parking in resumable state"
            );
        } else if wait_kind == WaitKind::Shutdown {
            tracing::info!(
                agent_did = %self.agent_config.agent_did,
                request_id = %ctx.request.request_id,
                error = %gents_protocol::failure_text::BoundedErrorChain(error.as_ref()),
                "graceful shutdown during request execution; parking in resumable state"
            );
        }
        if let Some(record) = ctx.hook_record {
            if let Err(persist_error) = record.work_started().await {
                return OwnedWorkOutcome::observed(
                    TaskAgentResult::Failure,
                    Some(format!(
                        "could not retain task hook state before recovery parking: {persist_error}"
                    )),
                    true,
                );
            }
        }
        let parked: Result<bool> = async {
            if ctx.lifecycle.state == LocalLifecycleState::Claimed {
                ctx.lifecycle
                    .begin_owned_execution(ctx.stream_writer)
                    .await?;
            }
            match wait_kind {
                WaitKind::Backend => ctx.lifecycle.park_for_backend().await,
                WaitKind::Configuration => ctx.lifecycle.park_for_configuration().await,
                WaitKind::Store => ctx.lifecycle.park_for_store().await,
                WaitKind::Shutdown => ctx.lifecycle.park_for_shutdown().await,
            }
        }
        .await;
        match parked {
            Ok(true) => {
                record_current_request_outcome(match wait_kind {
                    WaitKind::Backend => "waiting_for_backend",
                    WaitKind::Configuration => "waiting_for_configuration",
                    WaitKind::Store => "waiting_for_store",
                    WaitKind::Shutdown => "waiting_for_shutdown",
                });
                OwnedWorkOutcome::Parked
            }
            Ok(false) => {
                let interrupted = ctx.interrupt_rx.borrow().is_some()
                    || match ctx.lifecycle.access() {
                        Ok(access) => {
                            gents_session::request::interrupt::request_interrupted_at_by_doc_id_with_access(
                                &access,
                                &ctx.request.doc_id,
                            )
                            .await
                            .ok()
                            .flatten()
                            .is_some()
                        }
                        Err(_) => false,
                    };
                if interrupted {
                    return OwnedWorkOutcome::Interrupted(RequestInterruptionSource::Inference);
                }
                let (ownership, ownership_error) = match ctx.lifecycle.owns_execution().await {
                    Ok(true) => (Ownership::Owned, None),
                    Ok(false) => (Ownership::NotOwned, None),
                    Err(ownership_error) => (Ownership::Unknown, Some(ownership_error)),
                };
                match park_disposition(ParkAttempt::Lost, ownership) {
                    ParkDisposition::Parked => OwnedWorkOutcome::Parked,
                    ParkDisposition::OwnershipLost => OwnedWorkOutcome::OwnershipLost,
                    ParkDisposition::UncertainParking => {
                        OwnedWorkOutcome::UncertainParking(ownership_error.unwrap_or_else(|| {
                            anyhow::anyhow!("park ownership could not be decided")
                        }))
                    }
                    ParkDisposition::Failed => OwnedWorkOutcome::observed(
                        TaskAgentResult::Failure,
                        Some(request_failure_reason(error)),
                        true,
                    ),
                }
            }
            Err(park_error) => {
                let refused =
                    gents_session::request::lifecycle::backend_wait::is_park_refused(&park_error);
                let (ownership, ownership_error) = match ctx.lifecycle.owns_execution().await {
                    Ok(true) => (Ownership::Owned, None),
                    Ok(false) => (Ownership::NotOwned, None),
                    Err(ownership_error) => (Ownership::Unknown, Some(ownership_error)),
                };
                let disposition = if wait_kind == WaitKind::Shutdown && !refused {
                    let already_parked =
                        matches!(ctx.lifecycle.is_waiting_for_backend().await, Ok(true));
                    if already_parked {
                        ctx.lifecycle.mark_already_parked().await;
                    }
                    shutdown_park_error_action(already_parked, ownership)
                } else {
                    let attempt = if refused {
                        ParkAttempt::Refused
                    } else {
                        ParkAttempt::Errored
                    };
                    park_disposition(attempt, ownership)
                };
                match disposition {
                    ParkDisposition::Parked => {
                        record_current_request_outcome(match wait_kind {
                            WaitKind::Backend => "waiting_for_backend",
                            WaitKind::Configuration => "waiting_for_configuration",
                            WaitKind::Store => "waiting_for_store",
                            WaitKind::Shutdown => "waiting_for_shutdown",
                        });
                        OwnedWorkOutcome::Parked
                    }
                    ParkDisposition::OwnershipLost => OwnedWorkOutcome::OwnershipLost,
                    ParkDisposition::UncertainParking => {
                        OwnedWorkOutcome::UncertainParking(ownership_error.unwrap_or(park_error))
                    }
                    ParkDisposition::Failed => OwnedWorkOutcome::observed(
                        TaskAgentResult::Failure,
                        Some(request_failure_reason(error)),
                        true,
                    ),
                }
            }
        }
    }
}

struct SettlementContext<'a> {
    lifecycle: &'a mut RequestLifecycle,
    stream_writer: &'a DefraStreamWriter,
    request: &'a AgentRequest,
    hook_record: Option<&'a gents_tools::task_hooks::TaskHookRecordHandle>,
    interrupt_rx: &'a nuclei::sync::watch::Receiver<
        Option<gents_session::request::interrupt::InterruptIntent>,
    >,
}

/// Lean `RuntimeReconcile.InFlightSelection.OwnedWorkFailure`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub(super) enum OwnedWorkFailure {
    BackendUnavailable,
    ConfigurationUnavailable,
    TransientStore,
    GracefulShutdown,
    Permanent,
}

/// Lean `RuntimeReconcile.InFlightSelection.OwnedWorkAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize), serde(rename_all = "snake_case"))]
enum OwnedWorkAction {
    OwnershipLost,
    DrainFailed,
    ParkBackend,
    ParkConfiguration,
    ParkStore,
    ParkShutdown,
    Fail,
}

fn classify_error_failure(error: &anyhow::Error) -> OwnedWorkFailure {
    if gents_store::config_client::is_transient_store_failure_in(error.as_ref()) {
        OwnedWorkFailure::TransientStore
    } else {
        OwnedWorkFailure::Permanent
    }
}

/// Lean `RuntimeReconcile.InFlightSelection.classifyStreamError`.
pub(super) fn classify_stream_error(
    error: &gents_loop::error::LoopStreamError,
) -> OwnedWorkFailure {
    match error.loop_verdict() {
        Some((gents_loop::error::LoopVerdict::BackendUnavailable, _)) => {
            OwnedWorkFailure::BackendUnavailable
        }
        Some((gents_loop::error::LoopVerdict::ConfigurationUnavailable, _)) => {
            OwnedWorkFailure::ConfigurationUnavailable
        }
        _ if gents_store::config_client::is_transient_store_failure_in(error) => {
            OwnedWorkFailure::TransientStore
        }
        _ if error
            .capture_refusal()
            .is_some_and(gents_loop::completion_retry::capture_refusal_parks) =>
        {
            OwnedWorkFailure::TransientStore
        }
        _ => OwnedWorkFailure::Permanent,
    }
}

/// Lean `RuntimeReconcile.InFlightSelection.ownedWorkFailureAction`.
fn owned_work_failure_action(
    shutdown_drain_failed: bool,
    ownership_lost: bool,
    failure: OwnedWorkFailure,
) -> OwnedWorkAction {
    if shutdown_drain_failed {
        OwnedWorkAction::DrainFailed
    } else if ownership_lost {
        OwnedWorkAction::OwnershipLost
    } else {
        match failure {
            OwnedWorkFailure::BackendUnavailable => OwnedWorkAction::ParkBackend,
            OwnedWorkFailure::ConfigurationUnavailable => OwnedWorkAction::ParkConfiguration,
            OwnedWorkFailure::TransientStore => OwnedWorkAction::ParkStore,
            OwnedWorkFailure::GracefulShutdown => OwnedWorkAction::ParkShutdown,
            OwnedWorkFailure::Permanent => OwnedWorkAction::Fail,
        }
    }
}

/// A work failure caused by losing the execution lease is not this execution's
/// failure to report.
async fn lost_execution_ownership(lifecycle: &RequestLifecycle, error: &anyhow::Error) -> bool {
    if gents_session::request::lifecycle::ExecutionOwnershipLost::occurs_in(error) {
        return true;
    }
    matches!(lifecycle.owns_execution().await, Ok(false))
}

/// Lean `Runtime.ParkOutcome.ParkAttempt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum ParkAttempt {
    Parked,
    AlreadyParked,
    Lost,
    Refused,
    Errored,
}

/// Lean `Runtime.ParkOutcome.Ownership`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum Ownership {
    Owned,
    NotOwned,
    Unknown,
}

/// Lean `Runtime.ParkOutcome.ParkDisposition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum ParkDisposition {
    Parked,
    OwnershipLost,
    UncertainParking,
    Failed,
}

/// Lean `Runtime.ParkOutcome.parkDisposition`.
pub(in crate::runtime::agent) fn park_disposition(
    attempt: ParkAttempt,
    ownership: Ownership,
) -> ParkDisposition {
    match (attempt, ownership) {
        (ParkAttempt::Parked | ParkAttempt::AlreadyParked, _) => ParkDisposition::Parked,
        (ParkAttempt::Lost, Ownership::NotOwned) => ParkDisposition::OwnershipLost,
        (ParkAttempt::Lost, Ownership::Unknown) => ParkDisposition::UncertainParking,
        (ParkAttempt::Lost, Ownership::Owned) => ParkDisposition::Failed,
        (ParkAttempt::Refused, Ownership::Owned) => ParkDisposition::Failed,
        (ParkAttempt::Refused, Ownership::NotOwned) => ParkDisposition::OwnershipLost,
        (ParkAttempt::Refused, Ownership::Unknown) => ParkDisposition::UncertainParking,
        (ParkAttempt::Errored, _) => ParkDisposition::UncertainParking,
    }
}

/// Lean `Runtime.ParkOutcome.shutdownParkErrorAction`.
pub(in crate::runtime::agent) fn shutdown_park_error_action(
    already_parked: bool,
    ownership: Ownership,
) -> ParkDisposition {
    if already_parked {
        ParkDisposition::Parked
    } else {
        match ownership {
            Ownership::Owned => ParkDisposition::Failed,
            Ownership::NotOwned => ParkDisposition::OwnershipLost,
            Ownership::Unknown => ParkDisposition::UncertainParking,
        }
    }
}

/// The stop signals, hook record and worker permit one request's owned work
/// runs under.
pub(super) struct OwnedWorkScope<'a> {
    pub(super) shutdown: nuclei::sync::watch::Receiver<bool>,
    pub(super) interrupt_rx:
        nuclei::sync::watch::Receiver<Option<gents_session::request::interrupt::InterruptIntent>>,
    pub(super) hook_record: Option<&'a gents_tools::task_hooks::TaskHookRecordHandle>,
    pub(super) worker:
        Option<&'a std::sync::Arc<crate::runtime::agent::worker_capacity::WorkerLease>>,
}

pub(super) enum OwnedWorkOutcome {
    Interrupted(RequestInterruptionSource),
    Parked,
    UncertainParking(anyhow::Error),
    Observed {
        observation: gents_tools::task_hooks::TaskAgentResult,
        reason: Option<String>,
        release_writer_binding: bool,
    },
    OwnershipLost,
    DrainFailed(anyhow::Error),
}

impl OwnedWorkOutcome {
    pub(super) fn observed(
        observation: gents_tools::task_hooks::TaskAgentResult,
        reason: Option<String>,
        release_writer_binding: bool,
    ) -> Self {
        Self::Observed {
            observation,
            reason,
            release_writer_binding,
        }
    }

    pub(super) fn observation(&self) -> gents_tools::task_hooks::TaskAgentResult {
        match self {
            Self::Interrupted(_) => gents_tools::task_hooks::TaskAgentResult::Cancelled,
            Self::Parked | Self::UncertainParking(_) => {
                gents_tools::task_hooks::TaskAgentResult::Parked
            }
            Self::Observed { observation, .. } => *observation,
            Self::OwnershipLost | Self::DrainFailed(_) => {
                gents_tools::task_hooks::TaskAgentResult::Interrupted
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        classify_stream_error, owned_work_failure_action, park_disposition,
        shutdown_park_error_action, OwnedWorkAction, OwnedWorkFailure, Ownership, ParkAttempt,
        ParkDisposition,
    };

    #[test]
    fn classify_stream_error_replays_the_lean_owner() {
        use gents_loop::error::LoopVerdict;
        use gents_loop::provider::error::{
            loop_stream_error, loop_verdict_error, CompletionError, StreamingError,
        };
        use gents_loop::rendered_request::scope::CaptureFailureKind;
        use gents_loop::stream_processor::StreamProcessorError;
        use gents_protocol::error_chain::ErrorChain;
        use gents_session::request::seam_error::RuntimeSeamError;

        let transient_store = || gents_store::config_client::ConfigClientError::PhaseTimeout {
            phase: "commit",
            timeout: std::time::Duration::from_secs(60),
        };
        gents_lean_vocab::families::runtime_reconcile_in_flight_selection_classify_stream_error::replay::<
            OwnedWorkFailure,
            String,
        >(|input| {
            let error = match input.kind.as_str() {
                "backend_unavailable" => {
                    loop_verdict_error(LoopVerdict::BackendUnavailable, "backend down".into())
                }
                "configuration_unavailable" => loop_verdict_error(
                    LoopVerdict::ConfigurationUnavailable,
                    "config unavailable".into(),
                ),
                "steering_publication_transient_store" => {
                    let seam = RuntimeSeamError::from(anyhow::Error::new(transient_store()));
                    let proc_error = StreamProcessorError::Writer(Box::new(seam));
                    loop_stream_error(StreamingError::Completion(
                        CompletionError::publication_failed(
                            "steering publication failed",
                            proc_error,
                        ),
                    ))
                }
                "steering_publication_permanent" => {
                    let seam = RuntimeSeamError::from(anyhow::anyhow!("permission denied"));
                    let proc_error = StreamProcessorError::Writer(Box::new(seam));
                    loop_stream_error(StreamingError::Completion(
                        CompletionError::publication_failed(
                            "steering publication failed",
                            proc_error,
                        ),
                    ))
                }
                "natural_finish_transient_store" => {
                    let seam = RuntimeSeamError::from(anyhow::Error::new(transient_store()));
                    let proc_error = StreamProcessorError::NaturalFinish(Box::new(seam));
                    loop_stream_error(StreamingError::Completion(CompletionError::ProviderError(
                        format!("finish or intake failed: {}", ErrorChain(&proc_error)),
                    )))
                }
                "capture_transient_store" => {
                    loop_stream_error(StreamingError::Completion(CompletionError::CaptureRefusal {
                        kind: CaptureFailureKind::PersistTransientStore,
                        message: "capture timed out".into(),
                    }))
                }
                "generic_transient_store" => {
                    loop_stream_error(StreamingError::Completion(CompletionError::RequestError(
                        Box::new(transient_store()),
                    )))
                }
                "other" => loop_stream_error(StreamingError::Completion(
                    CompletionError::ProviderError("permanent provider error".into()),
                )),
                other => panic!("unexpected stream error kind: {other}"),
            };
            classify_stream_error(&error)
        });
    }

    #[test]
    fn park_disposition_replays_the_lean_owner() {
        gents_lean_vocab::families::runtime_park_outcome_park_disposition::replay::<
            Ownership,
            ParkAttempt,
            ParkDisposition,
        >(|i| park_disposition(i.attempt, i.ownership));
    }

    #[test]
    fn shutdown_park_error_action_replays_the_lean_owner() {
        gents_lean_vocab::families::runtime_park_outcome_shutdown_park_error_action::replay::<
            Ownership,
            ParkDisposition,
        >(|i| shutdown_park_error_action(i.already_parked, i.ownership));
    }

    #[test]
    fn owned_work_failure_action_replays_the_lean_owner() {
        gents_lean_vocab::families::runtime_reconcile_in_flight_selection_owned_work_failure_action::replay::<
            OwnedWorkAction,
            OwnedWorkFailure,
        >(|i| owned_work_failure_action(i.shutdown_drain_failed, i.ownership_lost, i.failure));
    }
}
