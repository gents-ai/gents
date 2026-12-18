mod approvals;
pub(crate) mod streaming;

use std::future::Future;
use std::path::Path;

use anyhow::{bail, Result};
use gents_protocol::operations::request::{
    DeliveryChoice, MessageSendInput, RequestInterruptInput, RequestOperationError, RequestReceipt,
    RequestWaitInput,
};
use gents_protocol::request_input::RequestInput;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_session::plugin_approval::Answer;
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};

use crate::operation_failure::OperationFailure;
use crate::request_helpers::{client_signer, request_output_envelope, request_ref};
use crate::RequestOutputEnvelope;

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
    pub(crate) detach: bool,
    pub(crate) max_turns: Option<u32>,
    pub(crate) steer: bool,
    pub(crate) unrestricted_run: bool,
}

/// Sends `message` as a turn of `session`, or of a new session, and prints the reply. A turn
/// still running in that session finishes first unless `steer` asks to steer it. Only the reply
/// reaches stdout, so `gents -p` can feed a pipe, and an approval the turn asks for is denied
/// because nobody is there to answer it.
pub(crate) async fn print_reply(request: PrintReply<'_>) -> Result<()> {
    let PrintReply {
        home,
        graphql,
        node_did,
        agent_did,
        session,
        message,
        detach,
        max_turns,
        steer,
        unrestricted_run,
    } = request;
    // The turn is the User's: it is signed by the CLI's client key, never the Node's.
    gents_service::home_state::client_identity_for(home).await?;
    let session_id = session.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
    let access = ConfigAccess::Graphql(graphql.clone());
    let signer = client_signer(&access)?;
    let receipt = gents::operations::request::send(
        &access,
        &signer,
        MessageSendInput {
            node_did: node_did.to_owned(),
            session_id: Some(session_id),
            agent_did: agent_did.map(str::to_owned),
            content: message.to_owned(),
            input: RequestInput {
                unrestricted_run,
                max_turns,
                ..Default::default()
            },
            delivery: DeliveryChoice::steer_when(steer),
            ..Default::default()
        },
    )
    .await
    .map_err(|error| send_error(home, error))?;
    if detach {
        eprintln!(
            "Request {} is running in session {}.\nFollow it with `gents utils debug response wait {} --home {}`",
            receipt.request_id,
            receipt.session_id,
            receipt.request_id,
            crate::shell_word(home),
        );
        return Ok(());
    }
    let envelope = wait_for_reply(home, &access, &receipt).await?;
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

#[derive(Debug, thiserror::Error)]
pub(crate) enum PrintWaitError {
    #[error(transparent)]
    Stopped(#[from] WaitStopped),
    #[error("Interrupted request {request_id} in session {session_id}; the node acknowledged it.")]
    Interrupted {
        request_id: String,
        session_id: String,
    },
}

pub(crate) fn wait_stopped_exit_code(error: &(dyn std::error::Error + 'static)) -> Option<i32> {
    gents_protocol::error_chain::find_map_source(error, |cause| {
        if let Some(error) = gents_protocol::error_chain::as_owner::<PrintWaitError>(cause) {
            return Some(match error {
                PrintWaitError::Interrupted { .. } => 130,
                PrintWaitError::Stopped(_) => 4,
            });
        }
        gents_protocol::error_chain::as_owner::<WaitStopped>(cause).map(|_| 4)
    })
}

async fn wait_for_reply(
    home: &Path,
    access: &ConfigAccess,
    receipt: &RequestReceipt,
) -> Result<RequestOutputEnvelope, PrintWaitError> {
    wait_for_reply_until(home, access, receipt, wait_for_interrupt()).await
}

async fn wait_for_reply_until<F>(
    home: &Path,
    access: &ConfigAccess,
    receipt: &RequestReceipt,
    interrupt: F,
) -> Result<RequestOutputEnvelope, PrintWaitError>
where
    F: Future<Output = ()>,
{
    let input = RequestWaitInput {
        request: request_ref(&receipt.node_did, &receipt.request_id),
        timeout_secs: PRINT_TIMEOUT_SECS,
        poll_secs: PRINT_POLL_SECS,
    };
    let mut state = None;
    let mut interrupt = std::pin::pin!(interrupt);
    let mut was_interrupted = false;
    loop {
        let wait =
            gents_session::operations::request::wait(access, input.clone(), &mut state, || {
                deny_pending_approvals(home, &receipt.session_id)
            });
        let result = if was_interrupted {
            wait.await
        } else {
            nuclei::select! {
                result = wait => result,
                _ = &mut interrupt => {
                    was_interrupted = true;
                    let request = request_ref(&receipt.node_did, &receipt.request_id);
                    gents::operations::request::interrupt(access, RequestInterruptInput { request })
                        .await
                        .map_err(|error| {
                            stopped_wait(home, receipt, state, wait_reason(&error))
                        })?;
                    let row = gents_session::operations::request::get(
                        access,
                        &request_ref(&receipt.node_did, &receipt.request_id),
                    )
                    .await
                    .map_err(|error| {
                        stopped_wait(home, receipt, state, wait_reason(&error))
                    })?;
                    if row.lifecycle_state.is_some_and(|state| state.is_terminal()) {
                        return Err(PrintWaitError::Interrupted {
                            request_id: receipt.request_id.clone(),
                            session_id: receipt.session_id.clone(),
                        });
                    }
                    continue;
                }
            }
        };
        if was_interrupted {
            if let Err(error) = result {
                let terminal = gents_session::operations::request::get(
                    access,
                    &request_ref(&receipt.node_did, &receipt.request_id),
                )
                .await
                .ok()
                .and_then(|row| row.lifecycle_state)
                .is_some_and(RequestLifecycleState::is_terminal);
                if !terminal {
                    return Err(stopped_wait(home, receipt, state, wait_reason(&error)));
                }
            }
            return Err(PrintWaitError::Interrupted {
                request_id: receipt.request_id.clone(),
                session_id: receipt.session_id.clone(),
            });
        }
        let (row, output) =
            result.map_err(|error| stopped_wait(home, receipt, state, wait_reason(&error)))?;
        return request_output_envelope(&row, output)
            .map_err(|_| stopped_wait(home, receipt, state, "the reply could not be decoded"));
    }
}

fn stopped_wait(
    home: &Path,
    receipt: &RequestReceipt,
    state: Option<RequestLifecycleState>,
    reason: &'static str,
) -> PrintWaitError {
    PrintWaitError::Stopped(WaitStopped::new(
        home,
        &receipt.request_id,
        &receipt.session_id,
        state,
        reason,
    ))
}

async fn wait_for_interrupt() {
    #[cfg(unix)]
    {
        use nuclei::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                nuclei::select! {
                    _ = nuclei::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(error) => {
                tracing::warn!(%error, "failed to install SIGTERM handler; waiting for Ctrl-C");
                let _ = nuclei::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = nuclei::signal::ctrl_c().await;
    }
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

    use super::turn_failure;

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
        let stopped = nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            super::wait_for_reply(home.path(), &observer, &receipt),
        )
        .await
        .unwrap()
        .unwrap_err();
        server.abort();
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert_eq!(crate::wait_stopped_exit_code(&stopped), Some(4));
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

    #[nuclei::test]
    async fn a_signal_interrupts_the_request_and_waits_for_acknowledgement() {
        let home = gents_documents::test_support::SignedHome::start(
            "print-interrupt",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let agent = gents_inference::test_support::default_agent(&home).await;
        let receipt = gents_session::operations::request::send(
            &home.user_access,
            &home.user,
            super::MessageSendInput {
                node_did: home.node_did().to_owned(),
                session_id: Some("print-interrupt-session".into()),
                request_id: Some("print-interrupt-request".into()),
                agent_did: Some(agent.agent_did),
                content: "one turn".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let error = nuclei::time::timeout(
            gents_store::test_support::STALL_CEILING,
            super::wait_for_reply_until(home.path(), &home.user_access, &receipt, async {}),
        )
        .await
        .expect("the interrupt must be acknowledged before the stall ceiling")
        .unwrap_err();

        assert!(matches!(error, super::PrintWaitError::Interrupted { .. }));
        assert_eq!(crate::wait_stopped_exit_code(&error), Some(130));
        let row = gents_session::operations::request::get(
            &home.user_access,
            &super::request_ref(&receipt.node_did, &receipt.request_id),
        )
        .await
        .unwrap();
        assert_eq!(
            row.lifecycle_state,
            Some(gents_protocol::request_lifecycle::RequestLifecycleState::Interrupted)
        );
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
}
