use std::path::Path;
use std::pin::Pin;

use futures_util::{Stream, StreamExt};
use gents_protocol::operations::request::{
    RequestInterruptInput, RequestOperationError, RequestReceipt, RequestRef, RequestWaitInput,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use gents_store::config_client::ConfigAccess;

use crate::operation_failure::OperationFailure;

use super::{deny_pending_approvals, wait_reason, PRINT_POLL_SECS};

const INTERRUPT_ACK_TIMEOUT_SECS: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminationSignal {
    Interrupt,
    Terminate,
}

impl TerminationSignal {
    pub(crate) const fn exit_code(self) -> i32 {
        match self {
            Self::Interrupt => 130,
            Self::Terminate => 143,
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Interrupt => "SIGINT",
            Self::Terminate => "SIGTERM",
        }
    }
}

impl std::fmt::Display for TerminationSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Lean `PrintSignal.Phase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
pub(super) enum PrintPhase {
    BeforeSend,
    Sending,
    AwaitingSend,
    Waiting,
    Interrupting,
    Terminal,
}

/// Lean `PrintSignal.SignalAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
pub(super) enum SignalAction {
    ExitImmediately,
    Detach,
    AwaitSendThenInterrupt,
    AwaitSendThenDetach,
    InterruptAndAwaitAck,
}

/// Lean `PrintSignal.SendOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
pub(super) enum SendOutcome {
    Confirmed,
    ReceiptUnavailable,
    Unconfirmed,
    Rejected,
}

/// Lean `PrintSignal.PostSendAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
pub(super) enum PostSendAction {
    InterruptAndAwaitAck,
    DetachConfirmed,
    ReportSendError,
}

/// Lean `PrintSignal.TargetObservation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
pub(super) enum TargetObservation {
    Active,
    SupersededWithSuccessor,
    Terminal,
    Missing,
}

/// Lean `PrintSignal.TargetAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
pub(super) enum TargetAction {
    FollowSuccessor,
    InterruptTarget,
    AlreadyTerminal,
}

/// Lean `PrintSignal.targetAction`.
pub(super) fn target_action(observed: TargetObservation) -> TargetAction {
    match observed {
        TargetObservation::SupersededWithSuccessor => TargetAction::FollowSuccessor,
        TargetObservation::Active | TargetObservation::Missing => TargetAction::InterruptTarget,
        TargetObservation::Terminal => TargetAction::AlreadyTerminal,
    }
}

pub(super) fn observe_state(state: Option<RequestLifecycleState>) -> TargetObservation {
    match state {
        Some(RequestLifecycleState::Superseded) => TargetObservation::SupersededWithSuccessor,
        Some(state) if state.is_terminal() => TargetObservation::Terminal,
        Some(_) | None => TargetObservation::Active,
    }
}

fn observe_target(row: Option<&AgentRequestRow>, current_id: &str) -> TargetObservation {
    let Some(row) = row else {
        return TargetObservation::Missing;
    };
    if row.request_id != current_id {
        return TargetObservation::SupersededWithSuccessor;
    }
    observe_state(row.lifecycle_state)
}

/// Lean `PrintSignal.signalAction`.
pub(super) fn signal_action(phase: PrintPhase, detach: bool) -> SignalAction {
    match phase {
        PrintPhase::BeforeSend
        | PrintPhase::AwaitingSend
        | PrintPhase::Interrupting
        | PrintPhase::Terminal => SignalAction::ExitImmediately,
        PrintPhase::Sending => {
            if detach {
                SignalAction::AwaitSendThenDetach
            } else {
                SignalAction::AwaitSendThenInterrupt
            }
        }
        PrintPhase::Waiting => {
            if detach {
                SignalAction::Detach
            } else {
                SignalAction::InterruptAndAwaitAck
            }
        }
    }
}

/// Lean `PrintSignal.postSendAction`.
pub(super) fn post_send_action(outcome: SendOutcome, detach: bool) -> PostSendAction {
    match (detach, outcome) {
        (
            false,
            SendOutcome::Confirmed | SendOutcome::ReceiptUnavailable | SendOutcome::Unconfirmed,
        ) => PostSendAction::InterruptAndAwaitAck,
        (false, SendOutcome::Rejected) => PostSendAction::ReportSendError,
        (true, SendOutcome::Confirmed | SendOutcome::ReceiptUnavailable) => {
            PostSendAction::DetachConfirmed
        }
        (true, SendOutcome::Unconfirmed | SendOutcome::Rejected) => PostSendAction::ReportSendError,
    }
}

pub(super) fn classify_send_outcome(
    result: &Result<RequestReceipt, RequestOperationError>,
) -> SendOutcome {
    match result {
        Ok(_) => SendOutcome::Confirmed,
        Err(RequestOperationError::ReceiptUnavailable { .. }) => SendOutcome::ReceiptUnavailable,
        Err(RequestOperationError::Unconfirmed { .. }) => SendOutcome::Unconfirmed,
        Err(_) => SendOutcome::Rejected,
    }
}

pub(super) fn detach_reason(signal: TerminationSignal) -> &'static str {
    match signal {
        TerminationSignal::Interrupt => "--detach received SIGINT",
        TerminationSignal::Terminate => "--detach received SIGTERM",
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PrintSignalExit {
    #[error("Received {signal}; exiting before sending.")]
    BeforeSend { signal: TerminationSignal },
    #[error("Received {signal}; request {request_id} in session {session_id} stopped ({state}).")]
    Acknowledged {
        signal: TerminationSignal,
        request_id: String,
        session_id: String,
        state: &'static str,
    },
    #[error(
        "Received second {signal}; exiting without waiting for interrupt acknowledgement (last observed state {state}).\nRequest {request_id} in session {session_id}\nInterrupt it with `gents utils debug request interrupt {request_id} --wait --home {home}`"
    )]
    Forced {
        signal: TerminationSignal,
        request_id: String,
        session_id: String,
        state: &'static str,
        home: String,
    },
}

impl PrintSignalExit {
    pub(super) fn exit_code(&self) -> i32 {
        match self {
            Self::BeforeSend { signal }
            | Self::Acknowledged { signal, .. }
            | Self::Forced { signal, .. } => signal.exit_code(),
        }
    }

    pub(super) fn acknowledged(
        signal: TerminationSignal,
        request_id: &str,
        session_id: &str,
        state: Option<RequestLifecycleState>,
    ) -> Self {
        Self::Acknowledged {
            signal,
            request_id: request_id.to_owned(),
            session_id: session_id.to_owned(),
            state: state.map_or("unknown", RequestLifecycleState::as_str),
        }
    }

    pub(super) fn forced(
        signal: TerminationSignal,
        request_id: &str,
        session_id: &str,
        state: Option<RequestLifecycleState>,
        home: &Path,
    ) -> Self {
        Self::Forced {
            signal,
            request_id: request_id.to_owned(),
            session_id: session_id.to_owned(),
            state: state.map_or("unknown", RequestLifecycleState::as_str),
            home: crate::shell_word(home),
        }
    }
}

pub(crate) fn signal_exit_code(error: &(dyn std::error::Error + 'static)) -> Option<i32> {
    gents_protocol::error_chain::find_map_source(error, |cause| {
        gents_protocol::error_chain::as_owner::<PrintSignalExit>(cause)
            .map(PrintSignalExit::exit_code)
    })
}

#[derive(Debug, thiserror::Error)]
pub(super) enum PrintInterruptError {
    #[error(
        "Received {signal}, but failed to interrupt request {request_id} in session {session_id} (last observed state {state}).\nInterrupt it with `gents utils debug request interrupt {request_id} --wait --home {home}`"
    )]
    InterruptFailed {
        signal: TerminationSignal,
        request_id: String,
        session_id: String,
        state: &'static str,
        home: String,
        #[source]
        source: OperationFailure,
    },
    #[error(
        "Received {signal} and requested interrupt for {request_id} in session {session_id}, but waiting for acknowledgement failed because {reason} (last observed state {state}).\nCheck it with `gents utils debug response wait {request_id} --home {home}`"
    )]
    AckFailed {
        signal: TerminationSignal,
        request_id: String,
        session_id: String,
        state: &'static str,
        reason: &'static str,
        home: String,
    },
}

pub(super) struct InterruptTarget {
    pub(super) request: RequestRef,
    pub(super) session_id: String,
}

fn forced_on_interrupting(
    second: TerminationSignal,
    detach: bool,
    target: &InterruptTarget,
    state: Option<RequestLifecycleState>,
    home: &Path,
) -> anyhow::Error {
    match signal_action(PrintPhase::Interrupting, detach) {
        SignalAction::ExitImmediately => PrintSignalExit::forced(
            second,
            &target.request.request_id,
            &target.session_id,
            state,
            home,
        )
        .into(),
        other => unreachable!("PrintSignal.second_signal_always_exits_immediately: {other:?}"),
    }
}

pub(super) async fn interrupt_and_await_ack<S>(
    home: &Path,
    access: &ConfigAccess,
    mut target: InterruptTarget,
    first_signal: TerminationSignal,
    mut state: Option<RequestLifecycleState>,
    detach: bool,
    signals: &mut Pin<&mut S>,
) -> anyhow::Error
where
    S: Stream<Item = TerminationSignal>,
{
    let mut visited = rapidhash::RapidHashSet::default();
    loop {
        if !visited.insert(target.request.request_id.clone()) {
            break;
        }
        let resolved = {
            let mut resolve_fut = std::pin::pin!(
                gents_session::operations::request::resolve_current(access, &target.request)
            );
            nuclei::select! {
                result = &mut resolve_fut => Ok(result),
                second = next_signal(signals) => Err(second),
            }
        };
        let row = match resolved {
            Err(second) => return forced_on_interrupting(second, detach, &target, state, home),
            Ok(Ok(row)) => row,
            Ok(Err(_)) => None,
        };
        if let Some(row) = row.as_ref() {
            state = row.lifecycle_state.or(state);
        }
        match target_action(observe_target(row.as_ref(), &target.request.request_id)) {
            TargetAction::FollowSuccessor => {
                let Some(successor) = row else {
                    unreachable!("superseded observation carries successor row");
                };
                target.request.request_id = successor.request_id;
                target.request.requester_did =
                    successor.requester_did.or(target.request.requester_did);
                continue;
            }
            TargetAction::AlreadyTerminal => {
                return PrintSignalExit::acknowledged(
                    first_signal,
                    &target.request.request_id,
                    &target.session_id,
                    state,
                )
                .into();
            }
            TargetAction::InterruptTarget => {}
        }

        let interrupt_outcome = {
            let mut interrupt_fut = std::pin::pin!(gents::operations::request::interrupt(
                access,
                RequestInterruptInput {
                    request: target.request.clone(),
                },
            ));
            nuclei::select! {
                result = &mut interrupt_fut => Ok(result),
                second = next_signal(signals) => Err(second),
            }
        };
        match interrupt_outcome {
            Err(second) => return forced_on_interrupting(second, detach, &target, state, home),
            Ok(Ok(_receipt)) => {}
            Ok(Err(source)) => {
                return PrintInterruptError::InterruptFailed {
                    signal: first_signal,
                    request_id: target.request.request_id,
                    session_id: target.session_id,
                    state: state.map_or("unknown", RequestLifecycleState::as_str),
                    home: crate::shell_word(home),
                    source: OperationFailure::from(source),
                }
                .into();
            }
        }

        let after_outcome = {
            let mut resolve_fut = std::pin::pin!(
                gents_session::operations::request::resolve_current(access, &target.request)
            );
            nuclei::select! {
                result = &mut resolve_fut => Ok(result),
                second = next_signal(signals) => Err(second),
            }
        };
        match after_outcome {
            Err(second) => return forced_on_interrupting(second, detach, &target, state, home),
            Ok(Ok(row)) => {
                if let Some(row) = row.as_ref() {
                    state = row.lifecycle_state.or(state);
                }
                match target_action(observe_target(row.as_ref(), &target.request.request_id)) {
                    TargetAction::FollowSuccessor => {
                        let Some(successor) = row else {
                            unreachable!("superseded observation carries successor row");
                        };
                        target.request.request_id = successor.request_id;
                        target.request.requester_did =
                            successor.requester_did.or(target.request.requester_did);
                        continue;
                    }
                    TargetAction::AlreadyTerminal => {
                        return PrintSignalExit::acknowledged(
                            first_signal,
                            &target.request.request_id,
                            &target.session_id,
                            state,
                        )
                        .into();
                    }
                    TargetAction::InterruptTarget => break,
                }
            }
            Ok(Err(_)) => break,
        }
    }

    let ack_outcome = {
        let input = RequestWaitInput {
            request: target.request.clone(),
            timeout_secs: INTERRUPT_ACK_TIMEOUT_SECS,
            poll_secs: PRINT_POLL_SECS,
        };
        let mut wait_fut = std::pin::pin!(gents_session::operations::request::wait(
            access,
            input,
            &mut state,
            || deny_pending_approvals(home, &target.session_id),
        ));
        nuclei::select! {
            result = &mut wait_fut => Ok(result),
            second = next_signal(signals) => Err(second),
        }
    };
    match ack_outcome {
        Err(second) => forced_on_interrupting(second, detach, &target, state, home),
        Ok(Ok((row, _output))) => PrintSignalExit::acknowledged(
            first_signal,
            &target.request.request_id,
            &target.session_id,
            row.lifecycle_state.or(state),
        )
        .into(),
        Ok(Err(error)) => PrintInterruptError::AckFailed {
            signal: first_signal,
            request_id: target.request.request_id,
            session_id: target.session_id,
            state: state.map_or("unknown", RequestLifecycleState::as_str),
            reason: wait_reason(&error),
            home: crate::shell_word(home),
        }
        .into(),
    }
}

pub(super) async fn next_signal<S>(signals: &mut Pin<&mut S>) -> TerminationSignal
where
    S: Stream<Item = TerminationSignal>,
{
    match signals.next().await {
        Some(signal) => signal,
        None => std::future::pending().await,
    }
}

#[cfg(unix)]
pub(crate) fn signal_is_ignored(sig: libc::c_int) -> bool {
    let mut action = std::mem::MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: Passing a null `act` pointer queries the current disposition without modifying it.
    let rc = unsafe { libc::sigaction(sig, std::ptr::null(), action.as_mut_ptr()) };
    if rc != 0 {
        return false;
    }
    // SAFETY: `sigaction` returned 0 and initialized `action`.
    let action = unsafe { action.assume_init() };
    action.sa_sigaction == libc::SIG_IGN
}

struct OsSignalListener {
    #[cfg(unix)]
    interrupt: Option<nuclei::signal::unix::Signal>,
    #[cfg(unix)]
    terminate: Option<nuclei::signal::unix::Signal>,
}

impl OsSignalListener {
    fn install() -> Self {
        #[cfg(unix)]
        {
            use nuclei::signal::unix::{signal, SignalKind};
            let interrupt = if signal_is_ignored(libc::SIGINT) {
                None
            } else {
                match signal(SignalKind::interrupt()) {
                    Ok(stream) => Some(stream),
                    Err(error) => {
                        tracing::warn!(%error, "failed to install SIGINT handler");
                        None
                    }
                }
            };
            let terminate = if signal_is_ignored(libc::SIGTERM) {
                None
            } else {
                match signal(SignalKind::terminate()) {
                    Ok(stream) => Some(stream),
                    Err(error) => {
                        tracing::warn!(%error, "failed to install SIGTERM handler");
                        None
                    }
                }
            };
            Self {
                interrupt,
                terminate,
            }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    async fn recv(&mut self) -> Option<TerminationSignal> {
        #[cfg(unix)]
        {
            match (self.interrupt.as_mut(), self.terminate.as_mut()) {
                (Some(interrupt), Some(terminate)) => {
                    nuclei::select! {
                        received = interrupt.recv() => received.map(|()| TerminationSignal::Interrupt),
                        received = terminate.recv() => received.map(|()| TerminationSignal::Terminate),
                    }
                }
                (Some(interrupt), None) => interrupt
                    .recv()
                    .await
                    .map(|()| TerminationSignal::Interrupt),
                (None, Some(terminate)) => terminate
                    .recv()
                    .await
                    .map(|()| TerminationSignal::Terminate),
                (None, None) => std::future::pending().await,
            }
        }
        #[cfg(not(unix))]
        {
            nuclei::signal::ctrl_c()
                .await
                .ok()
                .map(|()| TerminationSignal::Interrupt)
        }
    }
}

/// Installs process-wide SIGINT/SIGTERM listeners once (preserving inherited `SIG_IGN`) so
/// signals arriving between send, wait and interrupt phases are buffered rather than lost.
pub(super) fn install_signals() -> impl Stream<Item = TerminationSignal> {
    futures_util::stream::unfold(OsSignalListener::install(), |mut listener| async move {
        listener.recv().await.map(|signal| (signal, listener))
    })
}

#[cfg(test)]
mod tests {
    use super::{post_send_action, signal_action, target_action};

    #[test]
    fn print_signal_signal_action_matches_lean() {
        gents_lean_vocab::families::print_signal_signal_action::replay(|input| {
            signal_action(input.phase, input.detach)
        });
    }

    #[test]
    fn print_signal_post_send_action_matches_lean() {
        gents_lean_vocab::families::print_signal_post_send_action::replay(|input| {
            post_send_action(input.outcome, input.detach)
        });
    }

    #[test]
    fn print_signal_target_action_matches_lean() {
        gents_lean_vocab::families::print_signal_target_action::replay(|input| {
            target_action(input.observed)
        });
    }
}
