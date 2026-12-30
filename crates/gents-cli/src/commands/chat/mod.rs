mod approvals;
mod signal;
pub(crate) mod streaming;

use std::path::Path;
use std::pin::Pin;

use anyhow::{bail, Result};
use futures_util::Stream;
use gents_protocol::operations::request::{
    DeliveryChoice, MessageSendInput, RequestOperationError, RequestReceipt, RequestRef,
    RequestWaitInput,
};
use gents_protocol::request_input::RequestInput;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_session::plugin_approval::Answer;
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};

use crate::operation_failure::OperationFailure;
use crate::request_helpers::{client_signer, request_output_envelope, request_ref};
use crate::RequestOutputEnvelope;

pub(crate) use signal::signal_exit_code;
use signal::{
    classify_send_outcome, detach_reason, interrupt_and_await_ack, next_signal, observe_state,
    post_send_action, signal_action, target_action, InterruptTarget, PostSendAction, PrintPhase,
    PrintSignalExit, SignalAction, TargetAction, TerminationSignal,
};
pub(crate) use streaming::stream_turn_progress;

/// A turn's own deadlines end it sooner; this only bounds a runtime that stops answering.
const PRINT_TIMEOUT_SECS: u64 = 86_400;
const PRINT_POLL_SECS: u64 = 1;

pub(crate) struct PrintReply<'a> {
    pub(crate) home: &'a Path,
    pub(crate) graphql: &'a GraphqlEndpoint,
    pub(crate) node_did: &'a str,
    pub(crate) agent_did: Option<&'a str>,
    pub(crate) session: Option<&'a str>,
    pub(crate) message: &'a str,
    pub(crate) max_turns: Option<u32>,
    pub(crate) write_within: Option<u32>,
    pub(crate) cwd: Option<String>,
    pub(crate) steer: bool,
    pub(crate) detach: bool,
    pub(crate) unrestricted_run: bool,
}

/// Sends `message` as a turn of `session`, or of a new session, and prints the reply. A turn
/// still running in that session finishes first unless `steer` asks to steer it. Only the reply
/// reaches stdout, so `gents -p` can feed a pipe, and an approval the turn asks for is denied
/// because nobody is there to answer it.
pub(crate) async fn print_reply(request: PrintReply<'_>) -> Result<()> {
    print_reply_with_signals(request, signal::install_signals()).await
}

async fn print_reply_with_signals<S>(request: PrintReply<'_>, signals: S) -> Result<()>
where
    S: Stream<Item = TerminationSignal>,
{
    let PrintReply {
        home,
        graphql,
        node_did,
        agent_did,
        session,
        message,
        max_turns,
        write_within,
        cwd,
        steer,
        detach,
        unrestricted_run,
    } = request;
    let mut signals = std::pin::pin!(signals);
    let identity = nuclei::select! {
        result = gents_service::home_state::client_identity_for(home) => Ok(result),
        sig = next_signal(&mut signals) => Err(sig),
    };
    match identity {
        Ok(result) => {
            result?;
        }
        Err(sig) => match signal_action(PrintPhase::BeforeSend, detach) {
            SignalAction::ExitImmediately => {
                return Err(PrintSignalExit::BeforeSend { signal: sig }.into());
            }
            other => unreachable!("PrintSignal.signalAction beforeSend: {other:?}"),
        },
    }
    let session_id = session.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    let request_id = uuid::Uuid::new_v4().to_string();
    eprintln!("request {request_id} in session {session_id}");
    let access = ConfigAccess::Graphql(graphql.clone());
    let signer = client_signer(&access)?;
    let input = MessageSendInput {
        node_did: node_did.to_owned(),
        session_id: Some(session_id.clone()),
        request_id: Some(request_id.clone()),
        agent_did: agent_did.map(str::to_owned),
        content: message.to_owned(),
        input: RequestInput {
            unrestricted_run,
            max_turns,
            write_within,
            // Nobody reads what the session does after the answer.
            ends_with_answer: true,
            cwd,
            ..Default::default()
        },
        delivery: DeliveryChoice::steer_when(steer),
        ..Default::default()
    };
    let send = SendContext {
        home,
        access: &access,
        signer: &signer,
        request_id: &request_id,
        session_id: &session_id,
        detach,
    };
    let receipt = send_or_handle_signal(send, input, &mut signals).await?;
    let envelope = wait_or_handle_signal(home, &access, &receipt, detach, &mut signals).await?;
    match gents_inference::served_target::load_session_turn_targets(
        &access,
        &receipt.node_did,
        &receipt.session_id,
    )
    .await
    {
        Ok(targets) => {
            if let Some(notice) = switch_notice_for_request(&targets, &receipt.request_id) {
                eprintln!("{notice}");
            }
        }
        Err(error) => {
            tracing::warn!(error = %error, "reading the turn's served target failed");
        }
    }
    if let Some(reason) = envelope
        .request
        .failure_reason
        .as_deref()
        .filter(|reason| !reason.trim().is_empty())
    {
        bail!("{}", turn_failure(reason));
    }
    let reply = chat_turn_text_content(&envelope);
    if !reply.trim().is_empty() {
        println!("{reply}");
    }
    Ok(())
}

struct SendContext<'a> {
    home: &'a Path,
    access: &'a ConfigAccess,
    signer: &'a dyn gents_store::identity::NodeIdentity,
    request_id: &'a str,
    session_id: &'a str,
    detach: bool,
}

async fn send_or_handle_signal<S>(
    ctx: SendContext<'_>,
    input: MessageSendInput,
    signals: &mut Pin<&mut S>,
) -> Result<RequestReceipt>
where
    S: Stream<Item = TerminationSignal>,
{
    let SendContext {
        home,
        access,
        signer,
        request_id,
        session_id,
        detach,
    } = ctx;
    let node_did = input.node_did.clone();
    let mut send_fut = std::pin::pin!(gents::operations::request::send(access, signer, input));
    let first = nuclei::select! {
        result = &mut send_fut => return result.map_err(|error| send_error(home, error)),
        sig = next_signal(signals) => sig,
    };
    match signal_action(PrintPhase::Sending, detach) {
        SignalAction::AwaitSendThenInterrupt | SignalAction::AwaitSendThenDetach => {
            let verb = if detach { "detaching" } else { "interrupting" };
            eprintln!(
                "Received {first}; waiting for request {request_id} submission to settle before {verb} (send again to exit immediately)..."
            );
            let settled = nuclei::select! {
                result = &mut send_fut => Ok(result),
                second = next_signal(signals) => Err(second),
            };
            let result = match settled {
                Ok(result) => result,
                Err(second) => match signal_action(PrintPhase::AwaitingSend, detach) {
                    SignalAction::ExitImmediately => {
                        return Err(PrintSignalExit::forced(
                            second, request_id, session_id, None, home,
                        )
                        .into());
                    }
                    other => {
                        unreachable!(
                            "PrintSignal.second_signal_always_exits_immediately: {other:?}"
                        )
                    }
                },
            };
            settle_send_after_signal(
                PostSendContext {
                    home,
                    access,
                    node_did: &node_did,
                    session_id,
                    detach,
                    first,
                },
                result,
                signals,
            )
            .await
        }
        other => unreachable!("PrintSignal.sending_always_awaits_send: {other:?}"),
    }
}

struct PostSendContext<'a> {
    home: &'a Path,
    access: &'a ConfigAccess,
    node_did: &'a str,
    session_id: &'a str,
    detach: bool,
    first: TerminationSignal,
}

async fn settle_send_after_signal<S>(
    ctx: PostSendContext<'_>,
    result: Result<RequestReceipt, RequestOperationError>,
    signals: &mut Pin<&mut S>,
) -> Result<RequestReceipt>
where
    S: Stream<Item = TerminationSignal>,
{
    let PostSendContext {
        home,
        access,
        node_did,
        session_id,
        detach,
        first,
    } = ctx;
    let outcome = classify_send_outcome(&result);
    match post_send_action(outcome, detach) {
        PostSendAction::InterruptAndAwaitAck => {
            let target = match result {
                Ok(receipt) => InterruptTarget {
                    request: RequestRef {
                        node_did: receipt.node_did,
                        requester_did: receipt.requester_did,
                        request_id: receipt.request_id,
                    },
                    session_id: receipt.session_id,
                },
                Err(RequestOperationError::ReceiptUnavailable {
                    request_id,
                    session_id,
                    ..
                }) => InterruptTarget {
                    request: request_ref(node_did, &request_id),
                    session_id,
                },
                Err(RequestOperationError::Unconfirmed { request_id, .. }) => InterruptTarget {
                    request: request_ref(node_did, &request_id),
                    session_id: session_id.to_owned(),
                },
                Err(_) => unreachable!("PrintSignal.rejected_send_never_interrupts"),
            };
            Err(interrupt_and_await_ack(home, access, target, first, None, detach, signals).await)
        }
        PostSendAction::DetachConfirmed => {
            let (request_id, session_id) = match result {
                Ok(receipt) => (receipt.request_id, receipt.session_id),
                Err(RequestOperationError::ReceiptUnavailable {
                    request_id,
                    session_id,
                    ..
                }) => (request_id, session_id),
                Err(_) => unreachable!("PrintSignal.detach_only_confirms_confirmed_sends"),
            };
            Err(WaitStopped::new(home, &request_id, &session_id, None, detach_reason(first)).into())
        }
        PostSendAction::ReportSendError => match result {
            Err(error) => Err(send_error(home, error)),
            Ok(_) => unreachable!("PrintSignal.postSendAction confirmed never reports error"),
        },
    }
}

async fn wait_or_handle_signal<S>(
    home: &Path,
    access: &ConfigAccess,
    receipt: &RequestReceipt,
    detach: bool,
    signals: &mut Pin<&mut S>,
) -> Result<RequestOutputEnvelope>
where
    S: Stream<Item = TerminationSignal>,
{
    let target = RequestRef {
        node_did: receipt.node_did.clone(),
        requester_did: receipt.requester_did.clone(),
        request_id: receipt.request_id.clone(),
    };
    let input = RequestWaitInput {
        request: target.clone(),
        timeout_secs: PRINT_TIMEOUT_SECS,
        poll_secs: PRINT_POLL_SECS,
    };
    let mut state = None;
    let outcome = {
        let mut wait_fut = std::pin::pin!(gents_session::operations::request::wait(
            access,
            input,
            &mut state,
            || deny_pending_approvals(home, &receipt.session_id),
        ));
        nuclei::select! {
            result = &mut wait_fut => Ok(result),
            sig = next_signal(signals) => Err(sig),
        }
    };
    match outcome {
        Ok(result) => finish_wait(home, receipt, state, result).map_err(Into::into),
        Err(sig) => {
            let phase = if target_action(observe_state(state)) == TargetAction::AlreadyTerminal {
                PrintPhase::Terminal
            } else {
                PrintPhase::Waiting
            };
            match signal_action(phase, detach) {
                SignalAction::Detach => Err(WaitStopped::new(
                    home,
                    &receipt.request_id,
                    &receipt.session_id,
                    state,
                    detach_reason(sig),
                )
                .into()),
                SignalAction::InterruptAndAwaitAck => {
                    eprintln!(
                        "Received {sig}; interrupting request {} (send again to exit without waiting)...",
                        receipt.request_id
                    );
                    Err(interrupt_and_await_ack(
                        home,
                        access,
                        InterruptTarget {
                            request: target,
                            session_id: receipt.session_id.clone(),
                        },
                        sig,
                        state,
                        detach,
                        signals,
                    )
                    .await)
                }
                SignalAction::ExitImmediately => Err(PrintSignalExit::acknowledged(
                    sig,
                    &receipt.request_id,
                    &receipt.session_id,
                    state,
                )
                .into()),
                other @ (SignalAction::AwaitSendThenInterrupt
                | SignalAction::AwaitSendThenDetach) => {
                    unreachable!("PrintSignal.signalAction waiting/terminal: {other:?}")
                }
            }
        }
    }
}

fn switch_notice_for_request<'a>(
    targets: &'a [gents_protocol::served_target::ServedTurn],
    request_id: &str,
) -> Option<&'a str> {
    targets
        .iter()
        .find(|target| target.request_id == request_id)
        .and_then(|target| target.notice.as_deref())
}

#[derive(Debug, thiserror::Error)]
#[error("Message sent. The wait stopped because {reason} (last observed state {state}).\nRequest {request_id} in session {session_id}\nFollow it with `gents utils debug response wait {request_id} --home {home}`")]
pub(crate) struct WaitStopped {
    request_id: String,
    session_id: String,
    state: &'static str,
    reason: &'static str,
    home: String,
}

fn send_error(home: &Path, error: RequestOperationError) -> anyhow::Error {
    match error {
        RequestOperationError::ReceiptUnavailable {
            ref request_id,
            ref session_id,
            ..
        } => WaitStopped::new(home, request_id, session_id, None, wait_reason(&error)).into(),
        error => OperationFailure::from(error).into(),
    }
}

fn wait_reason(error: &RequestOperationError) -> &'static str {
    match gents_store::config_client::access_error(error) {
        Some(cause) if cause.is_query_timeout() => "the query timed out",
        Some(cause) if cause.is_permission_denied() => "the node denied access",
        Some(cause) if cause.transport_error().is_some() => "the connection to the node failed",
        _ => match error {
            RequestOperationError::ReceiptUnavailable { .. } => {
                "the send receipt could not be read"
            }
            RequestOperationError::WaitTimedOut { .. } => "the request stopped making progress",
            RequestOperationError::OutputUnavailable { .. } => "the reply is unavailable",
            RequestOperationError::SuccessorInvalid { .. } => "the successor could not be verified",
            RequestOperationError::Ambiguous { .. } => "the request ID is ambiguous",
            _ => "the request could not be observed",
        },
    }
}

impl WaitStopped {
    fn new(
        home: &Path,
        request_id: &str,
        session_id: &str,
        state: Option<RequestLifecycleState>,
        reason: &'static str,
    ) -> Self {
        Self {
            request_id: request_id.to_owned(),
            session_id: session_id.to_owned(),
            reason,
            state: state.map_or("unknown", RequestLifecycleState::as_str),
            home: crate::shell_word(home),
        }
    }
}

pub(crate) fn wait_stopped_exit_code(error: &(dyn std::error::Error + 'static)) -> Option<i32> {
    gents_protocol::error_chain::find_map_source(error, |cause| {
        gents_protocol::error_chain::as_owner::<WaitStopped>(cause).map(|_| 4)
    })
}

fn finish_wait(
    home: &Path,
    receipt: &RequestReceipt,
    state: Option<RequestLifecycleState>,
    result: Result<
        (
            gents_protocol::row::AgentRequestRow,
            gents_session::session::CanonicalRequestOutput,
        ),
        RequestOperationError,
    >,
) -> Result<RequestOutputEnvelope, WaitStopped> {
    let stopped = |reason| {
        WaitStopped::new(
            home,
            &receipt.request_id,
            &receipt.session_id,
            state,
            reason,
        )
    };
    let (row, output) = result.map_err(|error| stopped(wait_reason(&error)))?;
    request_output_envelope(&row, output).map_err(|_| stopped("the reply could not be decoded"))
}

/// A turn refused because its agent has no model that answers is fixed in the shell, which
/// connects one, so that failure names it.
fn turn_failure(reason: &str) -> String {
    let unready = gents_protocol::node_readiness::unavailable_rejection_reason(reason);
    match unready.is_some_and(crate::commands::start::wants_a_model) {
        true => format!(
            "the agent's turn failed: {reason}. Run `gents` in a terminal to connect a model."
        ),
        false => format!("the agent's turn failed: {reason}"),
    }
}

async fn deny_pending_approvals(home: &Path, session_id: &str) -> Result<bool> {
    let (home, session_id) = (home.to_path_buf(), session_id.to_owned());
    nuclei::task::spawn_blocking(move || {
        approvals::answer_pending(&home, &session_id, |request| {
            eprintln!("{} Denied: `gents -p` has no one to ask.", request.prompt());
            Answer::Deny
        })
    })
    .await
}

fn terminal_presentation(
    envelope: &RequestOutputEnvelope,
) -> Option<&crate::CliOutputPresentation> {
    match &envelope.output {
        crate::CliOutputObservation::TerminalMessage { presentation, .. } => Some(presentation),
        crate::CliOutputObservation::TerminalNoMessage => None,
        _ => None,
    }
}

pub(crate) fn chat_turn_text_content(envelope: &RequestOutputEnvelope) -> &str {
    terminal_presentation(envelope)
        .map(|presentation| presentation.body_markdown.as_str())
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use gents_protocol::node_readiness::AgentReadinessUnavailableReason as Reason;

    use super::{switch_notice_for_request, turn_failure};

    #[test]
    fn only_an_unreadable_receipt_reports_a_confirmed_send() {
        use super::RequestOperationError;
        let home = std::path::Path::new("print home");
        let stopped = super::send_error(
            home,
            RequestOperationError::ReceiptUnavailable {
                request_id: "sent-id".into(),
                session_id: "session-id".into(),
                source: std::io::Error::other("offline").into(),
            },
        );
        assert_eq!(crate::wait_stopped_exit_code(stopped.as_ref()), Some(4));
        let diagnostic = stopped.to_string();
        for text in [
            "session-id",
            "state unknown",
            "receipt could not be read",
            "gents utils debug response wait sent-id",
            &crate::shell_word(home),
        ] {
            assert!(diagnostic.contains(text), "{diagnostic}");
        }
        for error in [
            RequestOperationError::ReceiptMismatch {
                request_id: "other".into(),
                reason: "wrong signer",
            },
            RequestOperationError::Unconfirmed {
                request_id: "uncertain".into(),
                source: std::io::Error::other("offline").into(),
            },
        ] {
            assert_eq!(
                crate::wait_stopped_exit_code(super::send_error(home, error).as_ref()),
                None
            );
        }
    }

    #[nuclei::test]
    async fn a_sent_turn_survives_a_read_timeout_and_remains_followable_on_wait_failure() {
        use axum::{routing::post, Json, Router};
        use gents_store::config_client::ConfigAccess;
        use serde_json::json;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let home = gents_documents::test_support::SignedHome::start(
            "print-wait",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let agent = gents_inference::test_support::default_agent(&home).await;
        let receipt = gents_session::operations::request::send(
            &home.user_access,
            &home.user,
            super::MessageSendInput {
                node_did: home.node_did().to_owned(),
                session_id: Some("print-session".into()),
                request_id: Some("print-request".into()),
                agent_did: Some(agent.agent_did),
                content: "one turn".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let row = gents_session::operations::request::get(
            &home.user_access,
            &super::request_ref(&receipt.node_did, &receipt.request_id),
        )
        .await
        .unwrap();
        let expected = row.lifecycle_state.unwrap().as_str();
        let mut wire = serde_json::to_value(row).unwrap();
        wire["_docID"] = json!(receipt.request_doc_id);
        wire["filed_under"] =
            json!({"node_did": receipt.node_did, "session_id": receipt.session_id});
        let attempts = Arc::new(AtomicUsize::new(0));
        let reads = attempts.clone();
        let app = Router::new().route("/graphql", post(move || {
            let response = match reads.fetch_add(1, Ordering::SeqCst) {
                0 => json!({"errors":[{"message":"query execution timed out after 30 seconds; raise or turn off the node's query timeout: api.query_timeout"}]}),
                1 => json!({"data":{"AgentRequest":[wire]}}),
                _ => json!({"errors":[{"message":"permission denied","extensions":{"code":"PERMISSION_DENIED"}}]}),
            };
            async move { Json(response) }
        }));
        let (addr, server) = gents_store::test_support::spawn_test_router(app).await;
        let observer = ConfigAccess::graphql(format!("http://{addr}/graphql"));
        let mut no_signals = std::pin::pin!(futures_util::stream::pending());
        let stopped = nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            super::wait_or_handle_signal(home.path(), &observer, &receipt, false, &mut no_signals),
        )
        .await
        .unwrap()
        .unwrap_err();
        server.abort();
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert_eq!(crate::wait_stopped_exit_code(stopped.as_ref()), Some(4));
        let diagnostic = stopped.to_string();
        for text in [
            "print-session",
            "denied access",
            expected,
            "gents utils debug response wait print-request",
            &crate::shell_word(home.path()),
        ] {
            assert!(diagnostic.contains(text), "{diagnostic}");
        }
        assert!(!diagnostic.contains("gents init"));
        home.store.node.shutdown().await.unwrap();
    }

    /// `gents -p` has no terminal to set a model up in, so a turn refused for want of one
    /// names the shell, never a file to edit.
    #[test]
    fn a_turn_refused_for_want_of_a_model_names_the_shell() {
        for reason in [
            Reason::BackendNotConfigured,
            Reason::BackendTemporarilyUnavailable,
            Reason::CredentialsRequired,
        ] {
            let failure = turn_failure(reason.public_message());
            assert!(failure.contains(reason.public_message()), "{failure}");
            assert!(
                failure.ends_with("Run `gents` in a terminal to connect a model."),
                "{failure}"
            );
            assert!(!failure.contains(".json"), "{failure}");
        }
        for other in [Reason::AgentDisabled.public_message(), "the model said no"] {
            assert_eq!(
                turn_failure(other),
                format!("the agent's turn failed: {other}")
            );
        }
    }

    fn channel_signals(
        rx: nuclei::sync::mpsc::UnboundedReceiver<super::TerminationSignal>,
    ) -> impl futures_util::Stream<Item = super::TerminationSignal> {
        futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|signal| (signal, rx))
        })
    }

    #[nuclei::test]
    async fn signal_interrupts_pending_request_and_awaits_terminal_state() {
        use super::{wait_or_handle_signal, TerminationSignal};
        use gents_protocol::request_lifecycle::RequestLifecycleState;

        let home = gents_documents::test_support::SignedHome::start(
            "print-signal-pending",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let agent = gents_inference::test_support::default_agent(&home).await;
        let receipt = gents_session::operations::request::send(
            &home.user_access,
            &home.user,
            super::MessageSendInput {
                node_did: home.node_did().to_owned(),
                session_id: Some("signal-session".into()),
                request_id: Some("signal-request".into()),
                agent_did: Some(agent.agent_did),
                content: "one turn".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (tx, rx) = nuclei::sync::mpsc::unbounded_channel();
        tx.send(TerminationSignal::Terminate).unwrap();
        let mut signals = std::pin::pin!(channel_signals(rx));
        let error = nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            wait_or_handle_signal(
                home.path(),
                &home.user_access,
                &receipt,
                false,
                &mut signals,
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(crate::signal_exit_code(error.as_ref()), Some(143));
        assert_eq!(crate::wait_stopped_exit_code(error.as_ref()), None);
        let diagnostic = error.to_string();
        for text in ["SIGTERM", "signal-request", "signal-session", "interrupted"] {
            assert!(diagnostic.contains(text), "{diagnostic}");
        }
        let row = gents_session::operations::request::get(
            &home.user_access,
            &super::request_ref(&receipt.node_did, &receipt.request_id),
        )
        .await
        .unwrap();
        assert_eq!(
            row.lifecycle_state,
            Some(RequestLifecycleState::Interrupted)
        );
        home.store.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn detach_on_signal_leaves_request_pending_and_exits_with_follow_code() {
        use super::{wait_or_handle_signal, TerminationSignal};
        use gents_protocol::request_lifecycle::RequestLifecycleState;

        let home = gents_documents::test_support::SignedHome::start(
            "print-signal-detach",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let agent = gents_inference::test_support::default_agent(&home).await;
        let receipt = gents_session::operations::request::send(
            &home.user_access,
            &home.user,
            super::MessageSendInput {
                node_did: home.node_did().to_owned(),
                session_id: Some("detach-session".into()),
                request_id: Some("detach-request".into()),
                agent_did: Some(agent.agent_did),
                content: "one turn".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (tx, rx) = nuclei::sync::mpsc::unbounded_channel();
        tx.send(TerminationSignal::Interrupt).unwrap();
        let mut signals = std::pin::pin!(channel_signals(rx));
        let error = nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            wait_or_handle_signal(home.path(), &home.user_access, &receipt, true, &mut signals),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(crate::wait_stopped_exit_code(error.as_ref()), Some(4));
        assert_eq!(crate::signal_exit_code(error.as_ref()), None);
        let diagnostic = error.to_string();
        for text in [
            "--detach received SIGINT",
            "detach-request",
            "detach-session",
            "gents utils debug response wait detach-request",
        ] {
            assert!(diagnostic.contains(text), "{diagnostic}");
        }
        let row = gents_session::operations::request::get(
            &home.user_access,
            &super::request_ref(&receipt.node_did, &receipt.request_id),
        )
        .await
        .unwrap();
        assert_eq!(row.lifecycle_state, Some(RequestLifecycleState::Pending));
        home.store.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn interrupt_failure_reports_clearly_and_exits_non_zero() {
        use super::{wait_or_handle_signal, TerminationSignal};
        use axum::{routing::post, Json, Router};
        use gents_store::config_client::ConfigAccess;
        use serde_json::json;
        use std::sync::Arc;

        let home = gents_documents::test_support::SignedHome::start(
            "print-signal-fail",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let agent = gents_inference::test_support::default_agent(&home).await;
        let receipt = gents_session::operations::request::send(
            &home.user_access,
            &home.user,
            super::MessageSendInput {
                node_did: home.node_did().to_owned(),
                session_id: Some("fail-session".into()),
                request_id: Some("fail-request".into()),
                agent_did: Some(agent.agent_did),
                content: "one turn".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let row = gents_session::operations::request::get(
            &home.user_access,
            &super::request_ref(&receipt.node_did, &receipt.request_id),
        )
        .await
        .unwrap();
        let mut wire = serde_json::to_value(row).unwrap();
        wire["_docID"] = json!(receipt.request_doc_id);
        let polled = Arc::new(nuclei::sync::Notify::new());
        let polled_router = polled.clone();
        let notified = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let notified_router = notified.clone();
        let app = Router::new().route(
            "/graphql",
            post(move || {
                let wire = wire.clone();
                let polled = polled_router.clone();
                let notified = notified_router.clone();
                async move {
                    if !notified.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        polled.notify_one();
                    }
                    Json(json!({"data":{"AgentRequest":[wire]}}))
                }
            }),
        );
        let (addr, server) = gents_store::test_support::spawn_test_router(app).await;
        let observer = ConfigAccess::graphql(format!("http://{addr}/graphql"));
        let (tx, rx) = nuclei::sync::mpsc::unbounded_channel();
        let wait_task = nuclei::spawn({
            let home_path = home.path().to_path_buf();
            let receipt = receipt.clone();
            async move {
                let mut signals = std::pin::pin!(channel_signals(rx));
                wait_or_handle_signal(&home_path, &observer, &receipt, false, &mut signals).await
            }
        });
        nuclei::time::timeout(gents_store::test_support::STALL_CEILING, polled.notified())
            .await
            .unwrap();
        tx.send(TerminationSignal::Interrupt).unwrap();
        let error = nuclei::time::timeout(gents_store::test_support::STALL_CEILING, wait_task)
            .await
            .unwrap()
            .unwrap_err();
        server.abort();
        assert_eq!(crate::signal_exit_code(error.as_ref()), None);
        assert_eq!(crate::wait_stopped_exit_code(error.as_ref()), None);
        let diagnostic = error.to_string();
        for text in [
            "failed to interrupt",
            "fail-request",
            "fail-session",
            "gents utils debug request interrupt fail-request --wait",
        ] {
            assert!(diagnostic.contains(text), "{diagnostic}");
        }
        assert!(
            error.source().is_some(),
            "cause must remain attached as error source"
        );
        home.store.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn unconfirmed_send_not_found_on_interrupt_reports_failure_with_request_id() {
        use super::{
            settle_send_after_signal, PostSendContext, RequestOperationError, TerminationSignal,
        };

        let home = gents_documents::test_support::SignedHome::start(
            "print-signal-unconfirmed",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let mut no_signals = std::pin::pin!(futures_util::stream::pending());
        let error = settle_send_after_signal(
            PostSendContext {
                home: home.path(),
                access: &home.user_access,
                node_did: home.node_did(),
                session_id: "uncertain-session",
                detach: false,
                first: TerminationSignal::Interrupt,
            },
            Err(RequestOperationError::Unconfirmed {
                request_id: "uncertain-request".into(),
                source: std::io::Error::other("connection reset").into(),
            }),
            &mut no_signals,
        )
        .await
        .unwrap_err();
        assert_eq!(crate::signal_exit_code(error.as_ref()), None);
        assert_eq!(crate::wait_stopped_exit_code(error.as_ref()), None);
        let diagnostic = error.to_string();
        for text in [
            "failed to interrupt",
            "uncertain-request",
            "uncertain-session",
            "gents utils debug request interrupt uncertain-request --wait",
        ] {
            assert!(diagnostic.contains(text), "{diagnostic}");
        }
        home.store.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn rejected_send_after_signal_preserves_the_rejection_error() {
        use super::{
            settle_send_after_signal, PostSendContext, RequestOperationError, TerminationSignal,
        };

        let home = gents_documents::test_support::SignedHome::start(
            "print-signal-rejected",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let mut no_signals = std::pin::pin!(futures_util::stream::pending());
        let error = settle_send_after_signal(
            PostSendContext {
                home: home.path(),
                access: &home.user_access,
                node_did: home.node_did(),
                session_id: "rejected-session",
                detach: false,
                first: TerminationSignal::Interrupt,
            },
            Err(RequestOperationError::AgentUnavailable {
                node_did: home.node_did().to_owned(),
                agent_did: "did:key:missing".into(),
            }),
            &mut no_signals,
        )
        .await
        .unwrap_err();
        assert_eq!(crate::signal_exit_code(error.as_ref()), None);
        assert!(
            error.to_string().contains("did:key:missing"),
            "expected preserved rejection, got: {error}"
        );
        home.store.node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn second_signal_while_waiting_for_ack_exits_immediately() {
        use super::{wait_or_handle_signal, TerminationSignal};
        use axum::{routing::post, Json, Router};
        use gents_store::config_client::ConfigAccess;
        use serde_json::json;
        use std::sync::Arc;

        let home = gents_documents::test_support::SignedHome::start(
            "print-signal-second",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let agent = gents_inference::test_support::default_agent(&home).await;
        let receipt = gents_session::operations::request::send(
            &home.user_access,
            &home.user,
            super::MessageSendInput {
                node_did: home.node_did().to_owned(),
                session_id: Some("second-session".into()),
                request_id: Some("second-request".into()),
                agent_did: Some(agent.agent_did),
                content: "one turn".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let row = gents_session::operations::request::get(
            &home.user_access,
            &super::request_ref(&receipt.node_did, &receipt.request_id),
        )
        .await
        .unwrap();
        let mut wire = serde_json::to_value(row).unwrap();
        wire["_docID"] = json!(receipt.request_doc_id);
        let entered_interrupt = Arc::new(nuclei::sync::Notify::new());
        let entered_interrupt_router = entered_interrupt.clone();
        let release_interrupt = Arc::new(nuclei::sync::Notify::new());
        let release_interrupt_router = release_interrupt.clone();
        let polled = Arc::new(nuclei::sync::Notify::new());
        let polled_router = polled.clone();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count_router = count.clone();
        let app = Router::new().route(
            "/graphql",
            post(move || {
                let n = count_router.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let wire = wire.clone();
                let polled = polled_router.clone();
                let entered = entered_interrupt_router.clone();
                let release = release_interrupt_router.clone();
                async move {
                    if n == 0 {
                        polled.notify_one();
                        Json(json!({"data":{"AgentRequest":[wire]}}))
                    } else {
                        entered.notify_one();
                        release.notified().await;
                        Json(json!({"data":{"AgentRequest":[wire]}}))
                    }
                }
            }),
        );
        let (addr, server) = gents_store::test_support::spawn_test_router(app).await;
        let observer = ConfigAccess::graphql(format!("http://{addr}/graphql"));
        let (tx, rx) = nuclei::sync::mpsc::unbounded_channel();
        let wait_task = nuclei::spawn({
            let home_path = home.path().to_path_buf();
            let receipt = receipt.clone();
            async move {
                let mut signals = std::pin::pin!(channel_signals(rx));
                wait_or_handle_signal(&home_path, &observer, &receipt, false, &mut signals).await
            }
        });
        nuclei::time::timeout(gents_store::test_support::STALL_CEILING, polled.notified())
            .await
            .unwrap();
        tx.send(TerminationSignal::Interrupt).unwrap();
        nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            entered_interrupt.notified(),
        )
        .await
        .unwrap();
        tx.send(TerminationSignal::Interrupt).unwrap();
        let error = nuclei::time::timeout(gents_store::test_support::STALL_CEILING, wait_task)
            .await
            .unwrap()
            .unwrap_err();
        release_interrupt.notify_waiters();
        server.abort();
        assert_eq!(crate::signal_exit_code(error.as_ref()), Some(130));
        let diagnostic = error.to_string();
        for text in [
            "second SIGINT",
            "second-request",
            "second-session",
            "gents utils debug request interrupt second-request --wait",
        ] {
            assert!(diagnostic.contains(text), "{diagnostic}");
        }
        home.store.node.shutdown().await.unwrap();
    }

    #[test]
    fn print_reads_the_switched_turn_notice() {
        let targets = [
            gents_protocol::served_target::ServedTurn {
                request_id: "first".into(),
                backend_id: "zai-glm".into(),
                model_name: "glm-5.3".into(),
                switched_from: None,
                switch_reason: None,
                notice: None,
            },
            gents_protocol::served_target::ServedTurn {
                request_id: "second".into(),
                backend_id: "opencode-go".into(),
                model_name: "kimi-k3.1-pro".into(),
                switched_from: Some(gents_protocol::served_target::ServedTarget {
                    backend_id: "zai-glm".into(),
                    model_name: "glm-5.3".into(),
                }),
                switch_reason: Some(gents_protocol::served_target::SwitchReason {
                    kind: gents_protocol::served_target::SwitchReasonKind::UsageLimit,
                    backend_id: "zai-glm".into(),
                    resets_at: Some("2026-12-18T18:00:00Z".into()),
                }),
                notice: Some(
                    "Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00."
                        .into(),
                ),
            },
        ];
        assert_eq!(switch_notice_for_request(&targets, "first"), None);
        assert_eq!(
            switch_notice_for_request(&targets, "second"),
            Some("Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00.")
        );
    }
}
