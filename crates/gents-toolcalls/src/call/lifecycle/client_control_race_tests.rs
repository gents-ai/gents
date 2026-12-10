use gents_protocol::process_control::{
    OperatorProcessControlRequest, ProcessControlOutcome, ToolControlReceiptOutcome,
};
use nuclei::sync::CancellationToken;

use super::admission_fixture::{published_admission_with_owner, PublishedAdmissionOptions};
use super::{AwaitMode, ToolCallLifecycle};
use crate::call::control::client::{apply_claimed, ClaimedTarget};
use crate::call::hook::background_executions::BackgroundExecutionRegistry;

/// Applies a claimed `process_stop` the way the client-signed control owner
/// does after verifying the client's intent: as the selected Agent, through
/// the existing background process owner.
async fn client_stop(
    owner: &gents_session::request::lifecycle::RequestLifecycle,
    registry: &BackgroundExecutionRegistry,
    request: &OperatorProcessControlRequest,
) -> anyhow::Result<ProcessControlOutcome> {
    let access = owner.access()?;
    let node = access
        .local_node()
        .cloned()
        .expect("embedded request owner");
    let requester_did = owner.request().requester_did.clone();
    stop_as(
        &node,
        &access,
        &owner.actor_did()?,
        registry,
        request,
        requester_did.as_deref(),
    )
    .await
}

async fn stop_as(
    node: &std::sync::Arc<defra_node::Node>,
    access: &gents_store::config_client::ConfigAccess,
    agent: &::identity::Did,
    registry: &BackgroundExecutionRegistry,
    request: &OperatorProcessControlRequest,
    requester_did: Option<&str>,
) -> anyhow::Result<ProcessControlOutcome> {
    let target = ClaimedTarget {
        node_did: &request.node_did,
        session_id: &request.session_id,
        requester_did,
        tool_call_id: &request.tool_call_id,
        tool_call_doc_id: &request.tool_call_doc_id,
        action: "process_stop",
    };
    match apply_claimed(node, access, registry, agent, target).await? {
        ToolControlReceiptOutcome::Process(outcome) => Ok(outcome),
        other => anyhow::bail!("process stop produced {other:?}"),
    }
}

/// Loads as the owning Agent and binds its signer, as the runtime's tool owner does.
fn cancel_reply_of(outcome: &ProcessControlOutcome) -> gents_session::exec::CancelProcessReply {
    use gents_session::exec::CancelProcessReply;
    match outcome {
        ProcessControlOutcome::Cancelled { .. } => CancelProcessReply::Cancelled,
        ProcessControlOutcome::Lost => CancelProcessReply::Lost,
        ProcessControlOutcome::Unverified => CancelProcessReply::Unverified,
        other => panic!("{other:?} is not a background process stop"),
    }
}

async fn load_as_agent(
    owner: &gents_session::request::lifecycle::RequestLifecycle,
    request: &OperatorProcessControlRequest,
    requester_did: Option<&str>,
) -> ToolCallLifecycle {
    let access = owner.access().unwrap();
    let mut lifecycle = ToolCallLifecycle::load_by_doc_id_as(
        access
            .local_node()
            .cloned()
            .expect("embedded request owner"),
        owner.actor_did().unwrap(),
        &request.tool_call_doc_id,
        &request.node_did,
        &request.session_id,
        requester_did,
    )
    .await
    .unwrap()
    .expect("selected agent can read its tool call");
    lifecycle
        .bind_agent_signer(owner.managed_agent_signer())
        .unwrap();
    lifecycle
}

#[cfg(unix)]
#[nuclei::test]
async fn client_cancel_races_completion_without_replacing_terminal_state() {
    let (admission, request_owner) = published_admission_with_owner(PublishedAdmissionOptions {
        name: "operator-cancel-completion-race".into(),
        real_identity: true,
        await_mode: AwaitMode::Background,
        ..Default::default()
    })
    .await
    .unwrap();
    let requester_did = request_owner.request().requester_did.clone();
    let node = admission.node.clone();
    let mut tool = admission.tool;
    let request = OperatorProcessControlRequest {
        node_did: admission.node_did.clone(),
        session_id: tool.session_id().to_owned(),
        tool_call_id: tool.tool_call_id().to_owned(),
        tool_call_doc_id: tool.doc_id().unwrap().to_owned(),
    };
    let mut stale = load_as_agent(&request_owner, &request, requester_did.as_deref()).await;
    let records = tempfile::tempdir().unwrap();
    let registry =
        BackgroundExecutionRegistry::default().with_process_records(records.path().into());
    let token = CancellationToken::new();
    let reservation = registry
        .reserve(
            request.tool_call_id.clone(),
            request.tool_call_doc_id.clone(),
            token,
        )
        .unwrap();
    let process = gents_session::exec::ownership::test_support::OwnedTestProcess::spawn(Some(
        registry.process_recorder(&request.tool_call_id, &request.tool_call_doc_id),
    ))
    .await;

    let (completed, cancelled) = nuclei::join!(
        async {
            let result = tool.complete("finished").await;
            process.finish().await;
            drop(reservation);
            result
        },
        client_stop(&request_owner, &registry, &request),
    );
    let cancelled = cancelled.unwrap();
    let row = load_as_agent(&request_owner, &request, requester_did.as_deref()).await;
    assert!(row.is_terminal());
    let terminal = row.state().as_str().to_owned();
    assert!(matches!(terminal.as_str(), "completed" | "cancelled"));
    if let Err(error) = completed {
        assert_eq!(terminal, "cancelled");
        assert!(error
            .to_string()
            .contains("terminal raw tool result is not an exact extension"));
    }
    match cancelled {
        ProcessControlOutcome::Cancelled { .. } => assert_eq!(terminal, "cancelled"),
        ProcessControlOutcome::AlreadyTerminal { state } => assert_eq!(state, terminal),
        other => panic!("unexpected control outcome: {other:?}"),
    }
    let late = stale.complete("late completion").await.unwrap_err();
    assert!(late
        .to_string()
        .contains("terminal raw tool result is not an exact extension"));
    let repeated = client_stop(&request_owner, &registry, &request)
        .await
        .unwrap();
    assert_eq!(
        repeated,
        ProcessControlOutcome::AlreadyTerminal {
            state: terminal.clone()
        }
    );
    let reloaded = load_as_agent(&request_owner, &request, requester_did.as_deref()).await;
    assert_eq!(reloaded.state().as_str(), terminal);
    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(admission.path);
}

/// The stop loads the row running; the owner's completion then commits and
/// releases its execution before the stop looks for it.
#[nuclei::test]
async fn an_unowned_stop_names_a_completion_that_won() {
    use gents_lean_vocab::families::process_control_terminal_unowned_stop as family;
    for case in family::cases::<gents_session::exec::CancelProcessReply, String>() {
        let completion_first = case.input.completion_first;
        let (admission, request_owner) =
            published_admission_with_owner(PublishedAdmissionOptions {
                name: format!("operator-unowned-stop-{completion_first}"),
                real_identity: true,
                await_mode: AwaitMode::Background,
                ..Default::default()
            })
            .await
            .unwrap();
        let requester_did = request_owner.request().requester_did.clone();
        let node = admission.node.clone();
        let mut tool = admission.tool;
        let request = OperatorProcessControlRequest {
            node_did: admission.node_did.clone(),
            session_id: tool.session_id().to_owned(),
            tool_call_id: tool.tool_call_id().to_owned(),
            tool_call_doc_id: tool.doc_id().unwrap().to_owned(),
        };
        let loaded = load_as_agent(&request_owner, &request, requester_did.as_deref()).await;
        if completion_first {
            tool.complete("finished").await.unwrap();
        }
        let outcome = crate::call::control::cancel_loaded_background_tool_call(
            node.clone(),
            &BackgroundExecutionRegistry::default(),
            &gents_session::session::message::NoSessionMessageGoals,
            loaded,
            "explicit_cancel",
        )
        .await
        .unwrap();
        let (cancel_reply, already_terminal_state) = match outcome {
            ProcessControlOutcome::AlreadyTerminal { state } => (None, Some(state)),
            other => (Some(cancel_reply_of(&other)), None),
        };
        let row = load_as_agent(&request_owner, &request, requester_did.as_deref()).await;
        case.check(family::UnownedStopOutput {
            cancel_reply,
            already_terminal_state,
            terminal_state: row.state().as_str().to_owned(),
        });
        drop(request_owner);
        node.shutdown().await.expect("shut down test node");
        let _ = std::fs::remove_dir_all(admission.path);
    }
}

#[cfg(unix)]
#[nuclei::test]
async fn process_control_terminal_order_matches_lean_model() {
    for case in gents_lean_vocab::families::process_control_terminal_order::cases() {
        let cancel_first = case.input.cancel_first;
        let (admission, request_owner) =
            published_admission_with_owner(PublishedAdmissionOptions {
                name: format!("operator-terminal-order-{cancel_first}"),
                real_identity: true,
                await_mode: AwaitMode::Background,
                ..Default::default()
            })
            .await
            .unwrap();
        let requester_did = request_owner.request().requester_did.clone();
        let node = admission.node.clone();
        let mut tool = admission.tool;
        let request = OperatorProcessControlRequest {
            node_did: admission.node_did.clone(),
            session_id: tool.session_id().to_owned(),
            tool_call_id: tool.tool_call_id().to_owned(),
            tool_call_doc_id: tool.doc_id().unwrap().to_owned(),
        };
        let records = tempfile::tempdir().unwrap();
        let registry =
            BackgroundExecutionRegistry::default().with_process_records(records.path().into());
        let token = CancellationToken::new();
        let reservation = registry
            .reserve(
                request.tool_call_id.clone(),
                request.tool_call_doc_id.clone(),
                token.clone(),
            )
            .unwrap();
        let (stop, completion) = if cancel_first {
            let process = gents_session::exec::ownership::test_support::OwnedTestProcess::spawn(
                Some(registry.process_recorder(&request.tool_call_id, &request.tool_call_doc_id)),
            )
            .await;
            let worker = nuclei::spawn(async move {
                token.cancelled().await;
                process.finish().await;
                drop(reservation);
            });
            let stop = client_stop(&request_owner, &registry, &request)
                .await
                .unwrap();
            worker.await;
            let late = tool.complete("late completion").await;
            (stop, late)
        } else {
            let completion = tool.complete("first completion").await;
            drop(reservation);
            let stop = client_stop(&request_owner, &registry, &request)
                .await
                .unwrap();
            (stop, completion)
        };
        let (stop_cancelled, live_execution_cancelled, already_terminal_state) = match stop {
            ProcessControlOutcome::Cancelled {
                live_execution_cancelled,
            } => (true, Some(live_execution_cancelled), None),
            ProcessControlOutcome::AlreadyTerminal { state } => (false, None, Some(state)),
            other => panic!("unexpected control outcome: {other:?}"),
        };
        let (completion_accepted, completion_refused_terminal) = match completion {
            Ok(_) => (true, false),
            Err(error) => (
                false,
                error
                    .to_string()
                    .contains("terminal raw tool result is not an exact extension"),
            ),
        };
        let row = load_as_agent(&request_owner, &request, requester_did.as_deref()).await;
        case.check(
            gents_lean_vocab::families::process_control_terminal_order::RaceOutput {
                stop_cancelled,
                live_execution_cancelled,
                already_terminal_state,
                completion_accepted,
                completion_refused_terminal,
                terminal_state: row.state().as_str().to_owned(),
            },
        );
        drop(request_owner);
        node.shutdown().await.expect("shut down test node");
        let _ = std::fs::remove_dir_all(admission.path);
    }
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn client_unverified_stop_preserves_running_tool() {
    for case in gents_lean_vocab::families::process_stop_client_unverified::cases::<
        gents_session::exec::CancelProcessReply,
        String,
        String,
        String,
    >() {
        let (admission, request_owner) =
            published_admission_with_owner(PublishedAdmissionOptions {
                name: "operator-unverified-stop".into(),
                real_identity: true,
                await_mode: AwaitMode::Background,
                ..Default::default()
            })
            .await
            .unwrap();
        let requester_did = request_owner.request().requester_did.clone();
        let agent_access = request_owner.access().unwrap();
        let node = admission.node.clone();
        let tool = admission.tool;
        let request = OperatorProcessControlRequest {
            node_did: admission.node_did.clone(),
            session_id: tool.session_id().to_owned(),
            tool_call_id: tool.tool_call_id().to_owned(),
            tool_call_doc_id: tool.doc_id().unwrap().to_owned(),
        };
        let release_observed = std::sync::Arc::new(nuclei::sync::Notify::new());
        let registry = BackgroundExecutionRegistry::default()
            .with_stop_release_observer(release_observed.clone());
        let token = CancellationToken::new();
        let reservation = registry
            .reserve(
                request.tool_call_id.clone(),
                request.tool_call_doc_id.clone(),
                token.clone(),
            )
            .unwrap();
        let mut control = nuclei::spawn({
            let node_for_control = node.clone();
            let agent = request_owner.actor_did().unwrap();
            let registry = registry.clone();
            let request = request.clone();
            let requester_did = requester_did.clone();
            async move {
                stop_as(
                    &node_for_control,
                    &agent_access,
                    &agent,
                    &registry,
                    &request,
                    requester_did.as_deref(),
                )
                .await
            }
        });
        nuclei::select! {
            result = &mut control => panic!("control ended before signalling the live execution: {result:?}"),
            _ = token.cancelled() => {}
        }
        nuclei::time::pause();
        nuclei::time::advance(crate::call::hook::background_executions::LIVE_STOP_RELEASE_WAIT)
            .await;
        release_observed.notified().await;
        nuclei::time::resume();
        let outcome = control.await.unwrap();
        let row = load_as_agent(&request_owner, &request, requester_did.as_deref()).await;
        case.check(
            gents_lean_vocab::families::process_stop_client_unverified::ReplyOutput {
                cancel_reply: cancel_reply_of(&outcome),
                durable_state: row.state().as_str().to_owned(),
            },
        );
        drop(reservation);
        drop(request_owner);
        node.shutdown().await.expect("shut down test node");
        let _ = std::fs::remove_dir_all(admission.path);
    }
}

/// The worker commits what the case names after the stop signalled it and
/// before its release wait ends, and never releases.
#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_stop_whose_release_wait_ends_replies_from_the_row() {
    use gents_lean_vocab::families::process_control_terminal_release_wait_ended as family;
    for case in family::cases::<gents_session::exec::CancelProcessReply, String>() {
        let mut actions = vec!["Load"];
        match case.input.reread.as_str() {
            "cancelled" => actions.extend(["Observe", "CommitCancel"]),
            "completed" => actions.push("Complete"),
            "running" => {}
            other => panic!("unmapped worker outcome {other}"),
        }
        actions.extend(["Expire", "RereadRow"]);
        let (outcome, durable_state) = replay_stop(&actions).await;
        let (cancel_reply, already_terminal_state) = match outcome {
            ProcessControlOutcome::AlreadyTerminal { state } => (None, Some(state)),
            other => (Some(cancel_reply_of(&other)), None),
        };
        case.check(family::ReleaseWaitOutput {
            cancel_reply,
            already_terminal_state,
            durable_state,
        });
    }
}

async fn replay_stop(actions: &[&str]) -> (ProcessControlOutcome, String) {
    let (admission, request_owner) = published_admission_with_owner(PublishedAdmissionOptions {
        name: "operator-release-wait".into(),
        real_identity: true,
        await_mode: AwaitMode::Background,
        ..Default::default()
    })
    .await
    .unwrap();
    let requester_did = request_owner.request().requester_did.clone();
    let agent_access = request_owner.access().unwrap();
    let node = admission.node.clone();
    let mut tool = admission.tool;
    let request = OperatorProcessControlRequest {
        node_did: admission.node_did.clone(),
        session_id: tool.session_id().to_owned(),
        tool_call_id: tool.tool_call_id().to_owned(),
        tool_call_doc_id: tool.doc_id().unwrap().to_owned(),
    };
    let release_observed = std::sync::Arc::new(nuclei::sync::Notify::new());
    let registry =
        BackgroundExecutionRegistry::default().with_stop_release_observer(release_observed.clone());
    let token = CancellationToken::new();
    let mut reservation = Some(
        registry
            .reserve(
                request.tool_call_id.clone(),
                request.tool_call_doc_id.clone(),
                token.clone(),
            )
            .unwrap(),
    );
    let mut control = nuclei::spawn({
        let node_for_control = node.clone();
        let agent = request_owner.actor_did().unwrap();
        let registry = registry.clone();
        let request = request.clone();
        let requester_did = requester_did.clone();
        async move {
            stop_as(
                &node_for_control,
                &agent_access,
                &agent,
                &registry,
                &request,
                requester_did.as_deref(),
            )
            .await
        }
    });
    assert_eq!(actions.first(), Some(&"Load"));
    nuclei::select! {
        result = &mut control => panic!("control ended before signalling the live execution: {result:?}"),
        _ = token.cancelled() => {}
    }
    for action in &actions[1..] {
        match *action {
            "Observe" => assert!(token.is_cancelled()),
            "CommitCancel" => {
                tool.cancel_during_run_owned(
                    gents_protocol::tool_call::CancelCause::UserCancelled,
                    "explicit_cancel",
                )
                .await
                .unwrap();
            }
            "Complete" => tool.complete("finished").await.unwrap(),
            "Expire" => {
                nuclei::time::pause();
                nuclei::time::advance(
                    crate::call::hook::background_executions::LIVE_STOP_RELEASE_WAIT,
                )
                .await;
                release_observed.notified().await;
                nuclei::time::resume();
            }
            "Release" => drop(reservation.take().unwrap()),
            "RereadRow" | "Released" => break,
            other => panic!("unmapped stop action {other}"),
        }
    }
    assert!(matches!(actions.last(), Some(&"RereadRow" | &"Released")));
    let outcome = control.await.unwrap();
    let state = load_as_agent(&request_owner, &request, requester_did.as_deref())
        .await
        .state()
        .as_str()
        .to_owned();
    drop(reservation);
    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(admission.path);
    (outcome, state)
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn background_stop_release_traces() {
    use gents_lean_vocab::tla::replay::{Red, Trace};
    for json in [
        include_str!("../../../../gents/proofs/tla/generated/traces/MCBackgroundStopRelease.sample-1.json"),
        include_str!("../../../../gents/proofs/tla/generated/traces/MCBackgroundStopReleaseTerminalReread.json"),
        include_str!("../../../../gents/proofs/tla/generated/traces/MCBackgroundStopReleaseWallBound.json"),
    ] {
        let trace = Trace::load(json, "BackgroundStopRelease", &[]);
        let actions: Vec<_> = trace.steps.iter().map(|s| s.action.as_str()).collect();
        let (reply, row) = replay_stop(&actions).await;
        let cancelled = matches!(reply, ProcessControlOutcome::Cancelled { .. });
        let mut properties = vec![
            ("NoFalseAlreadyTerminal", !matches!(reply, ProcessControlOutcome::AlreadyTerminal { .. }) || row == "completed"),
            ("CancelledMeansCancelled", !cancelled || row == "cancelled"),
        ];
        let red = if trace.config == "MCBackgroundStopReleaseWallBound" {
            assert!(matches!(reply, ProcessControlOutcome::Unverified));
            properties.push(("ObserverAgrees", cancelled));
            Red::Premise
        } else {
            assert!(cancelled && row == "cancelled");
            Red::Defect
        };
        trace.check(red, &properties);
    }
}

#[nuclei::test]
async fn client_cancels_released_native_future_without_process_record() {
    for case in gents_lean_vocab::families::process_stop_client_released_native::cases::<
        gents_session::exec::CancelProcessReply,
        String,
        String,
        String,
    >() {
        let (admission, request_owner) =
            published_admission_with_owner(PublishedAdmissionOptions {
                name: "operator-generic-native-stop".into(),
                tool_name: Some("read".into()),
                real_identity: true,
                await_mode: AwaitMode::Background,
                ..Default::default()
            })
            .await
            .unwrap();
        let requester_did = request_owner.request().requester_did.clone();
        let node = admission.node.clone();
        let tool = admission.tool;
        let request = OperatorProcessControlRequest {
            node_did: admission.node_did.clone(),
            session_id: tool.session_id().to_owned(),
            tool_call_id: tool.tool_call_id().to_owned(),
            tool_call_doc_id: tool.doc_id().unwrap().to_owned(),
        };
        let registry = BackgroundExecutionRegistry::default();
        let token = CancellationToken::new();
        let reservation = registry
            .reserve(
                request.tool_call_id.clone(),
                request.tool_call_doc_id.clone(),
                token.clone(),
            )
            .unwrap();
        let worker = nuclei::spawn(async move {
            token.cancelled().await;
            drop(reservation);
        });
        let outcome = client_stop(&request_owner, &registry, &request)
            .await
            .unwrap();
        if let ProcessControlOutcome::Cancelled {
            live_execution_cancelled,
        } = outcome
        {
            assert!(live_execution_cancelled);
        }
        worker.await;
        let row = load_as_agent(&request_owner, &request, requester_did.as_deref()).await;
        case.check(
            gents_lean_vocab::families::process_stop_client_released_native::ReplyOutput {
                cancel_reply: cancel_reply_of(&outcome),
                durable_state: row.state().as_str().to_owned(),
            },
        );
        drop(request_owner);
        node.shutdown().await.expect("shut down test node");
        let _ = std::fs::remove_dir_all(admission.path);
    }
}
