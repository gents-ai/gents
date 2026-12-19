use super::*;
use gents_loop::session_hook::ForegroundResult;
use gents_store::test_support::STALL_CEILING;
use nuclei::sync::CancellationToken;

#[nuclei::test]
async fn background_request_observation_uses_selected_agent_authority() {
    use crate::call::lifecycle::admission_fixture::{
        published_admission_with_owner, PublishedAdmissionOptions,
    };

    let (admission, parent) = published_admission_with_owner(PublishedAdmissionOptions {
        name: "foreground-actor-observation".into(),
        tool_name: Some("bash".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    let node = admission.node.clone();
    let signer = admission
        .tool
        .access()
        .unwrap()
        .managed_agent_signer()
        .unwrap();
    let access = admission.tool.access().unwrap();
    let doc = admission.tool.doc_id().unwrap();
    let mut hook = DefraSessionHook::with_identity(
        node.clone(),
        &admission.node_did,
        FailurePolicy::default(),
    );
    hook.actor = Some(identity::Did::new(signer.did()).unwrap());
    hook = hook.with_managed_identity(&signer).unwrap();

    assert_eq!(hook.foreground_background_request(doc).await.unwrap(), None);
    assert!(
        gents_session::tool_control::background_status::request_foreground_backgrounding(
            &access,
            &admission.node_did,
            &parent.request().session_id,
            &parent.request().request_id,
            admission.tool.tool_call_id(),
        )
        .await
        .unwrap()
    );
    let expected = hook.foreground_background_request(doc).await.unwrap();
    assert!(expected.is_some());

    let node_view = gents_store::test_support::unrelated_document_reader(&node)
        .await
        .execute(&format!(
            r#"{{ AgentToolCall(filter: {{_docID: {{_eq: "{}"}}}}) {{_docID}} }}"#,
            gents_store::graphql::escape_graphql_string(doc),
        ))
        .await;
    assert!(node_view.is_err() || node_view.unwrap()["data"]["AgentToolCall"] == json!([]));

    let foreign = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("foreground-observation-foreign")
    })
    .await;
    hook.actor = Some(identity::Did::new(foreign.did()).unwrap());
    hook.agent_signer = None;
    assert!(hook.foreground_background_request(doc).await.is_err());
    node.shutdown().await.unwrap();
}

#[cfg(unix)]
#[nuclei::test]
async fn foreground_background_handoff_keeps_the_same_process_after_parent_completion() {
    for case in gents_lean_vocab::families::native_execution_contracts_background_handoff::cases() {
        let observed = foreground_handoff_after_parent_completion().await;
        case.check(Some(observed));
    }
}

#[cfg(unix)]
async fn foreground_handoff_after_parent_completion(
) -> gents_lean_vocab::families::native_execution_contracts_background_handoff::HandoffOutput {
    let dir = tempfile::tempdir().unwrap();
    let gate = dir.path().join("gate");
    assert!(std::process::Command::new("mkfifo")
        .arg(&gate)
        .status()
        .unwrap()
        .success());
    // The child reports its pid through a FIFO, so the read waits on the
    // child's write instead of polling for the file.
    let pid_file = dir.path().join("pid");
    assert!(std::process::Command::new("mkfifo")
        .arg(&pid_file)
        .status()
        .unwrap()
        .success());
    let node_db = gents_store::test_support::TestStore::start(
        "foreground-background-handoff-keeps-the-",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let hook = signed_hook(&node, FailurePolicy::default()).await;
    let session = hook.session_id().await.unwrap();
    let deadline = bind_interruptible_request(&hook, "handoff-parent", &session).await;
    let mut lifecycle = accepted_hook_tool_lifecycle(
        &hook,
        "handoff-command",
        "bash",
        "{}",
        deadline,
        gents_protocol::tool_call::AwaitMode::Foreground,
    )
    .await;
    lifecycle.start_running().await.unwrap();
    let tool_doc = lifecycle.doc_id().unwrap().to_owned();
    let request_doc = lifecycle.request_doc_id().unwrap().to_owned();
    let stale_replay = lifecycle.clone();
    hook.in_flight_lifecycles
        .lock()
        .await
        .insert("handoff-command".into(), lifecycle);
    let parent_token = CancellationToken::new();
    let parent_for_task = parent_token.clone();
    let task_hook = hook.clone();
    let cwd = dir.path().to_owned();
    let pid_arg = pid_file.to_string_lossy().into_owned();
    let gate_arg = gate.to_string_lossy().into_owned();
    let running = nuclei::spawn(async move {
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            Some(deadline),
            parent_for_task,
        )
        .call();
        task_hook.run_backgroundable_foreground("bash", "handoff-command", "{}", Box::new(move |envelope: gents_loop::tool::ToolCallEnvelope, _cleanup| Box::pin(async move {
                let token = envelope.runtime().map(|runtime| runtime.cancellation_token).unwrap_or_default();
                let result = gents_session::exec::run_managed_exec(gents_session::exec::ManagedExecRequest {
                    argv: vec!["/bin/sh".into(), "-c".into(), "printf '%s' $$ > \"$1\"; read value < \"$2\"; printf 'finished:%s' \"$value\"".into(), "sh".into(), pid_arg, gate_arg],
                    cwd, deadline_at: Some(deadline), cancellation_token: token,
                    max_output_bytes: 4096, stdin: Vec::new(), environment: None,
                    tool_name: Some("handoff-command".into()), live_output: None,
                    process_recorder: None,
                    linux_sandbox: None,
                }).await;
                match result {
                    gents_session::exec::ManagedExecOutcome::Exited { stdout, .. } =>
                        gents_loop::tool_call_lifecycle::ToolOutcome::Completed(String::from_utf8(stdout).unwrap()),
                    other => gents_loop::tool_call_lifecycle::ToolOutcome::from_tool_call_error(&format!("{other:?}")),
                }
            })), &scope_call).await
    });
    let pid: i32 = nuclei::time::timeout(STALL_CEILING, nuclei::fs::read_to_string(&pid_file))
        .await
        .expect("the child reports its pid")
        .unwrap()
        .parse()
        .unwrap();
    let access = hook.actor_access().unwrap();
    assert!(
        gents_session::tool_control::background_status::request_foreground_backgrounding(
            &access,
            &hook.node_did,
            &session,
            "handoff-parent",
            "handoff-command",
        )
        .await
        .unwrap()
    );
    let result = nuclei::time::timeout(STALL_CEILING, running).await.unwrap();
    let ForegroundResult::Backgrounded(receipt) = result else {
        panic!("expected background receipt");
    };
    stale_replay
        .clone()
        .background_with_receipt(&receipt)
        .await
        .unwrap();
    let capacity = gents_protocol::job::MAX_BACKGROUNDED_TOOLS_PER_PARENT;
    let mut fillers = Vec::new();
    let mut filler_ids = (1..=capacity)
        .map(|index| format!("handoff-capacity-{index}"))
        .collect::<Vec<_>>();
    let filler_calls = filler_ids
        .iter()
        .map(|id| (id.as_str(), None))
        .collect::<Vec<_>>();
    let filler_message = Message::Assistant {
        request_id: None,
        id: Some("handoff-capacity-turn".into()),
        content: filler_ids
            .iter()
            .map(|id| {
                AssistantContent::ToolCall(ToolCall {
                    raw_arguments: None,
                    id: id.clone(),
                    call_id: None,
                    function: ToolFunction {
                        name: "held_background_tool".into(),
                        arguments: serde_json::json!({}),
                    },
                    signature: None,
                    additional_params: None,
                })
            })
            .collect(),
    };
    publish_and_adopt_tool_turns(&hook, &filler_calls, filler_message).await;
    let overflow_id = filler_ids.pop().unwrap();
    for id in &filler_ids {
        let mut admitted = hook
            .adopt_accepted_tool_dispatch(
                &crate::call::hook::ToolDispatch {
                    internal_call_id: id,
                    provider_call_id: None,
                    request_id: "handoff-parent",
                    session_id: &session,
                    tool_name: "held_background_tool",
                    args: "{}",
                    deadline_at: deadline,
                },
                gents_protocol::tool_call::AwaitMode::Background,
            )
            .await
            .unwrap();
        admitted.start_running().await.unwrap();
        fillers.push(admitted);
    }
    let mut overflow = hook
        .adopt_accepted_tool_dispatch(
            &crate::call::hook::ToolDispatch {
                internal_call_id: &overflow_id,
                provider_call_id: None,
                request_id: "handoff-parent",
                session_id: &session,
                tool_name: "held_background_tool",
                args: "{}",
                deadline_at: deadline,
            },
            gents_protocol::tool_call::AwaitMode::Background,
        )
        .await
        .unwrap();
    let refusal = overflow.start_running().await.unwrap_err();
    assert_eq!(
        refusal
            .downcast_ref::<crate::call::hook::persistence::BackgroundSlotRefusal>()
            .and_then(|refusal| refusal.capacity()),
        Some(capacity)
    );
    stale_replay
        .clone()
        .background_with_receipt(&receipt)
        .await
        .unwrap();
    for filler in &mut fillers {
        filler
            .cancel_during_run(gents_protocol::tool_call::CancelCause::UserCancelled)
            .await
            .unwrap();
    }
    let receipt_rows = access.execute(&format!(r#"{{ AgentMessage(filter: {{ message_key: {{ _eq: "{}:background-receipt:{}" }} }}) {{ _docID }} }}"#, gents_store::graphql::escape_graphql_string(&session), gents_store::graphql::escape_graphql_string(&tool_doc))).await.unwrap();
    assert_eq!(
        receipt_rows["data"]["AgentMessage"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(gents_session::exec::status::active_native_executors()
        .iter()
        .any(|entry| entry.pid == pid));
    let handoff_in_flight = !hook.in_flight_lifecycles.lock().await.is_empty();
    let handed_off = fetch_tool_call_row(&hook, &session, "handoff-command").await;
    let handoff_tool_state = handed_off["lifecycle_state"].as_str().map(str::to_owned);
    {
        let mut fixtures = hook_execution_fixtures().lock().await;
        let fixture = fixtures
            .get_mut(&hook_execution_fixture_key(&hook, "handoff-parent"))
            .unwrap();
        let selection = fixture.writer.terminal_output(&request_doc).await;
        fixture
            .lifecycle
            .terminalize_owned(
                gents_session::request::lifecycle::RequestTerminalOutcome::Completed,
                selection,
                None,
            )
            .await
            .unwrap();
    }
    parent_token.cancel();
    assert!(gents_session::exec::status::active_native_executors()
        .iter()
        .any(|entry| entry.pid == pid));
    nuclei::fs::write(&gate, "released\n").await.unwrap();
    nuclei::time::timeout(
        STALL_CEILING,
        hook.background_executions
            .wait_for_completion("handoff-command"),
    )
    .await
    .unwrap();
    let row = fetch_tool_call_row(&hook, &session, "handoff-command").await;
    let completion_tool_state = row["lifecycle_state"].as_str().map(str::to_owned);
    assert_eq!(row["await_mode"], "background");
    let output =
        gents_session::session::tool_output_rows::observe_canonical_tool_output_with_access(
            &access,
            &tool_doc,
            &request_doc,
            &session,
            &hook.node_did,
            hook.active_requester_did().await.as_deref(),
        )
        .await
        .unwrap()
        .into_text();
    assert!(output.contains("finished:released"), "{output}");
    assert!(!gents_session::exec::status::active_native_executors()
        .iter()
        .any(|entry| entry.pid == pid));
    gents_lean_vocab::families::native_execution_contracts_background_handoff::HandoffOutput {
        handoff_in_flight,
        handoff_tool_state,
        completion_tool_state,
    }
}

#[nuclei::test]
async fn cancellation_winning_handoff_clears_the_request_and_cancels_the_same_execution() {
    let node_db = gents_store::test_support::TestStore::start(
        "cancellation-winning-handoff-clears-the-",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let hook = signed_hook(&node, FailurePolicy::default()).await;
    let session = hook.session_id().await.unwrap();
    let deadline = bind_interruptible_request(&hook, "handoff-cancel-parent", &session).await;
    let mut lifecycle = accepted_hook_tool_lifecycle(
        &hook,
        "handoff-cancel-command",
        "bash",
        "{}",
        deadline,
        gents_protocol::tool_call::AwaitMode::Foreground,
    )
    .await;
    lifecycle.start_running().await.unwrap();
    let doc = lifecycle.doc_id().unwrap().to_owned();
    hook.in_flight_lifecycles
        .lock()
        .await
        .insert("handoff-cancel-command".into(), lifecycle);
    let token = CancellationToken::new();
    let parent = token.clone();
    let (started, observed) = nuclei::sync::oneshot::channel();
    let runner = hook.clone();
    let running = nuclei::spawn(async move {
        let scope_call =
            gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(Some(deadline), parent)
                .call();
        runner
            .run_backgroundable_foreground(
                "bash",
                "handoff-cancel-command",
                "{}",
                Box::new(
                    move |envelope: gents_loop::tool::ToolCallEnvelope, _cleanup| {
                        Box::pin(async move {
                            let token = envelope
                                .runtime()
                                .map(|runtime| runtime.cancellation_token)
                                .unwrap_or_default();
                            let _ = started.send(token.clone());
                            token.cancelled().await;
                            gents_loop::tool_call_lifecycle::ToolOutcome::Cancelled
                        })
                    },
                ),
                &scope_call,
            )
            .await
    });
    let execution_token = observed.await.unwrap();
    let guard = hook.in_flight_lifecycles.lock().await;
    let access = hook.actor_access().unwrap();
    assert!(
        gents_session::tool_control::background_status::request_foreground_backgrounding(
            &access,
            &hook.node_did,
            &session,
            "handoff-cancel-parent",
            "handoff-cancel-command"
        )
        .await
        .unwrap()
    );
    token.cancel();
    drop(guard);
    let outcome = nuclei::time::timeout(STALL_CEILING, running).await.unwrap();
    assert!(matches!(
        outcome,
        ForegroundResult::Settled(gents_loop::tool_call_lifecycle::ToolOutcome::Cancelled)
    ));
    assert!(execution_token.is_cancelled());
    let doc = gents_store::graphql::escape_graphql_string(&doc);
    let state = access.execute(&format!(r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ await_mode background_requested_at }} }}"#)).await.unwrap();
    assert_eq!(
        state["data"]["AgentToolCall"][0]["await_mode"],
        "foreground"
    );
    assert!(state["data"]["AgentToolCall"][0]["background_requested_at"].is_null());
}

#[nuclei::test]
async fn refused_foreground_handoff_can_be_retried() {
    let node_db = gents_store::test_support::TestStore::start(
        "refused-foreground-handoff-can-be-retrie",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let hook = signed_hook(&node, FailurePolicy::default()).await;
    let session = hook.session_id().await.unwrap();
    let deadline = bind_interruptible_request(&hook, "retry-parent", &session).await;
    let mut lifecycle = accepted_hook_tool_lifecycle(
        &hook,
        "retry-command",
        "bash",
        "{}",
        deadline,
        gents_protocol::tool_call::AwaitMode::Foreground,
    )
    .await;
    lifecycle.start_running().await.unwrap();
    let doc = gents_store::graphql::escape_graphql_string(lifecycle.doc_id().unwrap());
    hook.in_flight_lifecycles
        .lock()
        .await
        .insert("retry-command".into(), lifecycle.clone());
    let (started, observed) = nuclei::sync::oneshot::channel();
    let (finish, finished) = nuclei::sync::oneshot::channel();
    let runner = hook.clone();
    let running = nuclei::spawn(async move {
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            Some(deadline),
            CancellationToken::new(),
        )
        .call();
        runner
            .run_backgroundable_foreground(
                "bash",
                "retry-command",
                "{}",
                Box::new(move |_, _cleanup| {
                    Box::pin(async move {
                        let _ = started.send(());
                        finished.await.unwrap();
                        gents_loop::tool_call_lifecycle::ToolOutcome::Completed("finished".into())
                    })
                }),
                &scope_call,
            )
            .await
    });
    observed.await.unwrap();
    hook.in_flight_lifecycles
        .lock()
        .await
        .remove("retry-command");
    let access = hook.actor_access().unwrap();
    assert!(
        gents_session::tool_control::background_status::request_foreground_backgrounding(
            &access,
            &hook.node_did,
            &session,
            "retry-parent",
            "retry-command"
        )
        .await
        .unwrap()
    );
    gents_store::test_support::read_when_changed(
        &node,
        "AgentToolCall",
        "the refused handoff clears its request",
        async || {
            let state = access.execute(&format!(r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ background_requested_at }} }}"#)).await.unwrap();
            if state["data"]["AgentToolCall"][0]["background_requested_at"].is_null() {
                return Ok(());
            }
            Err(state)
        },
    )
    .await;
    assert!(!running.is_finished());
    hook.in_flight_lifecycles
        .lock()
        .await
        .insert("retry-command".into(), lifecycle);
    assert!(
        gents_session::tool_control::background_status::request_foreground_backgrounding(
            &access,
            &hook.node_did,
            &session,
            "retry-parent",
            "retry-command"
        )
        .await
        .unwrap()
    );
    assert!(matches!(
        nuclei::time::timeout(STALL_CEILING, running).await.unwrap(),
        ForegroundResult::Backgrounded(_)
    ));
    finish.send(()).unwrap();
    nuclei::time::timeout(
        STALL_CEILING,
        hook.background_executions
            .wait_for_completion("retry-command"),
    )
    .await
    .unwrap();
}

#[nuclei::test]
async fn concurrent_background_starts_on_one_request_fill_exactly_the_ceiling() {
    let node_db = gents_store::test_support::TestStore::start(
        "concurrent-background-starts-on-one-requ",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let hook = signed_hook(&node, FailurePolicy::default()).await;
    let session = hook.session_id().await.unwrap();
    let deadline = bind_interruptible_request(&hook, "concurrent-parent", &session).await;
    let capacity = gents_protocol::job::MAX_BACKGROUNDED_TOOLS_PER_PARENT;
    let ids = (0..=capacity)
        .map(|index| format!("concurrent-start-{index}"))
        .collect::<Vec<_>>();
    let calls = ids.iter().map(|id| (id.as_str(), None)).collect::<Vec<_>>();
    let message = Message::Assistant {
        request_id: None,
        id: Some("concurrent-start-turn".into()),
        content: ids
            .iter()
            .map(|id| {
                AssistantContent::ToolCall(ToolCall {
                    raw_arguments: None,
                    id: id.clone(),
                    call_id: None,
                    function: ToolFunction {
                        name: "held_background_tool".into(),
                        arguments: serde_json::json!({}),
                    },
                    signature: None,
                    additional_params: None,
                })
            })
            .collect(),
    };
    publish_and_adopt_tool_turns(&hook, &calls, message).await;
    let mut starts = Vec::new();
    for id in &ids {
        starts.push(
            hook.adopt_accepted_tool_dispatch(
                &crate::call::hook::ToolDispatch {
                    internal_call_id: id,
                    provider_call_id: None,
                    request_id: "concurrent-parent",
                    session_id: &session,
                    tool_name: "held_background_tool",
                    args: "{}",
                    deadline_at: deadline,
                },
                gents_protocol::tool_call::AwaitMode::Background,
            )
            .await
            .unwrap(),
        );
    }
    let results =
        futures::future::join_all(starts.iter_mut().map(|start| start.start_running())).await;
    let refusals = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .map(|error| {
            error
                .downcast_ref::<crate::call::hook::persistence::BackgroundSlotRefusal>()
                .and_then(|refusal| refusal.capacity())
                .unwrap_or_else(|| panic!("unexpected start failure: {error:#}"))
        })
        .collect::<Vec<_>>();
    assert_eq!(refusals, vec![capacity]);
    for start in &mut starts {
        if start.state() == gents_protocol::tool_call::ToolCallState::Running {
            start
                .cancel_during_run(gents_protocol::tool_call::CancelCause::UserCancelled)
                .await
                .unwrap();
        }
    }
    node.shutdown().await.expect("shut down test node");
}

#[cfg(unix)]
#[nuclei::test]
async fn interrupted_foreground_with_unverified_exit_remains_background_controlled() {
    for transfer_case in gents_lean_vocab::families::contracts_r6_recovery_transfer::cases() {
        for row_case in gents_lean_vocab::families::process_stop_unverified_foreground::cases::<
            String,
            String,
            String,
        >() {
            let (transfer, row) =
                recover_unverified_foreground(transfer_case.input.pre_live_count).await;
            for receipt_case in
                gents_lean_vocab::families::process_stop_failed_handoff_receipt::cases::<
                    String,
                    String,
                >()
            {
                receipt_case.check(
                    failed_recovery_handoff_retains_physical_owner_until_periodic_recovery(
                        &transfer,
                    )
                    .await,
                );
            }
            row_case.check(row);
            transfer_case.check(transfer);
        }
    }
}

/// Fills the parent's background slots, then interrupts a foreground call
/// whose process exit is unverified: recovery transfers it to the background
/// owner, where it still counts against the next admission.
#[cfg(unix)]
async fn recover_unverified_foreground(
    occupied: u64,
) -> (
    gents_lean_vocab::families::contracts_r6_recovery_transfer::TransferOutput,
    gents_lean_vocab::families::process_stop_unverified_foreground::RowOutput<String>,
) {
    use gents_session::exec::ownership::test_support::OwnedTestProcess;
    let node_db = gents_store::test_support::TestStore::start(
        "interrupted-foreground-with-unverified-e",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let hook = signed_hook(&node, FailurePolicy::default()).await;
    let session = hook.session_id().await.unwrap();
    let deadline = bind_interruptible_request(&hook, "unverified-parent", &session).await;
    for index in 0..occupied {
        let mut occupied = accepted_hook_tool_lifecycle(
            &hook,
            &format!("occupied-recovery-{index}"),
            "held_background_tool",
            "{}",
            deadline,
            gents_protocol::tool_call::AwaitMode::Background,
        )
        .await;
        occupied.start_running().await.unwrap();
    }
    let mut lifecycle = accepted_hook_tool_lifecycle(
        &hook,
        "unverified-foreground",
        "bash",
        "{}",
        deadline,
        gents_protocol::tool_call::AwaitMode::Foreground,
    )
    .await;
    lifecycle.start_running().await.unwrap();
    let doc = lifecycle.doc_id().unwrap().to_owned();
    hook.in_flight_lifecycles
        .lock()
        .await
        .insert("unverified-foreground".into(), lifecycle);
    let parent = CancellationToken::new();
    let (process_tx, process_rx) = nuclei::sync::oneshot::channel();
    let registry = hook.background_executions.clone();
    let task_hook = hook.clone();
    let task_parent = parent.clone();
    let task_doc = doc.clone();
    let running = nuclei::spawn(async move {
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            Some(deadline),
            task_parent,
        )
        .call();
        task_hook
            .run_backgroundable_foreground(
                "bash",
                "unverified-foreground",
                "{}",
                Box::new(
                    move |envelope: gents_loop::tool::ToolCallEnvelope, _cleanup| {
                        Box::pin(async move {
                            let token = envelope
                                .runtime()
                                .map(|runtime| runtime.cancellation_token)
                                .unwrap_or_default();
                            let process = OwnedTestProcess::spawn(Some(
                                registry.process_recorder("unverified-foreground", &task_doc),
                            ))
                            .await;
                            process_tx.send(process).ok().unwrap();
                            token.cancelled().await;
                            gents_loop::tool_call_lifecycle::ToolOutcome::Cancelled
                        })
                    },
                ),
                &scope_call,
            )
            .await
    });
    let process = process_rx.await.unwrap();
    parent.cancel();
    let result = running.await;
    let transferred = matches!(result, ForegroundResult::Backgrounded(_));
    let row = fetch_tool_call_row(&hook, &session, "unverified-foreground").await;
    let mut overflow = accepted_hook_tool_lifecycle(
        &hook,
        "after-recovery-overflow",
        "held_background_tool",
        "{}",
        deadline,
        gents_protocol::tool_call::AwaitMode::Background,
    )
    .await;
    let refusal = overflow.start_running().await.unwrap_err();
    let counted = refusal
        .downcast_ref::<crate::call::hook::persistence::BackgroundSlotRefusal>()
        .and_then(|refusal| refusal.capacity());
    let retain_record = hook
        .background_executions
        .process_record("unverified-foreground", &doc)
        .is_some();
    assert!(matches!(
        hook.background_executions
            .stop_native_process("unverified-foreground", &doc)
            .await,
        gents_session::exec::ProcessStopOutcome::Stopped
            | gents_session::exec::ProcessStopOutcome::AlreadyExited
    ));
    assert!(
        hook.background_executions
            .contains("unverified-foreground", &doc)
            .await
    );
    hook.background_executions
        .recover_retained_foreground()
        .await;
    assert!(
        !hook
            .background_executions
            .contains("unverified-foreground", &doc)
            .await
    );
    process.finish().await;
    node.shutdown().await.expect("shut down test node");
    let durable_state = row["lifecycle_state"].as_str().unwrap().to_owned();
    (
        gents_lean_vocab::families::contracts_r6_recovery_transfer::TransferOutput {
            legal: transferred,
            await_mode: row["await_mode"].as_str().unwrap().to_owned(),
            terminal_state: durable_state.clone(),
            result: counted.map(|count| count.to_string()),
        },
        gents_lean_vocab::families::process_stop_unverified_foreground::RowOutput {
            durable_state,
            retain_record,
        },
    )
}

#[cfg(unix)]
async fn failed_recovery_handoff_retains_physical_owner_until_periodic_recovery(
    transfer: &gents_lean_vocab::families::contracts_r6_recovery_transfer::TransferOutput,
) -> gents_lean_vocab::families::process_stop_failed_handoff_receipt::HandoffReceiptOutput {
    use gents_session::exec::ownership::test_support::OwnedTestProcess;
    let node_db = gents_store::test_support::TestStore::start(
        "failed-recovery-handoff-retains-physical",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let root = gents_store::test_support::held_runtime_identity(node_db.node_identity.did());
    let mut hook =
        DefraSessionHook::with_identity(node.clone(), root.did(), FailurePolicy::default());
    let session = hook.session_id().await.unwrap();
    let deadline = bind_managed_hook_request(&mut hook, "recovery-parent", &root).await;
    let signer = hook_managed_identity(&hook, "recovery-parent").await;
    let mut lifecycle = accepted_hook_tool_lifecycle(
        &hook,
        "failed-handoff",
        "bash",
        "{}",
        deadline,
        gents_protocol::tool_call::AwaitMode::Foreground,
    )
    .await;
    lifecycle.start_running().await.unwrap();
    let doc = lifecycle.doc_id().unwrap().to_owned();
    let registry = hook.background_executions.clone();
    let reservation = registry
        .reserve(
            "failed-handoff".into(),
            doc.clone(),
            CancellationToken::new(),
        )
        .unwrap();
    let process =
        OwnedTestProcess::spawn(Some(registry.process_recorder("failed-handoff", &doc))).await;
    let (failed, count) =
        gents_store::config_client::ConfigApplyTxn::with_successful_mutation_failure_at(
            Some(1),
            hook.handoff_unverified_process(&mut lifecycle, "failed-handoff", &doc),
        )
        .await;
    assert_eq!(count, 1);
    assert!(failed.is_err());
    reservation.retain_for_recovery(lifecycle);
    assert!(registry.contains("failed-handoff", &doc).await);
    assert!(registry.process_record("failed-handoff", &doc).is_some());
    let row = fetch_tool_call_row(&hook, &session, "failed-handoff").await;
    assert_eq!(row["await_mode"], "foreground");
    assert_eq!(row["lifecycle_state"], transfer.terminal_state.as_str());
    let request_doc = hook.active_request_doc_id().await.unwrap();
    let escaped = gents_store::graphql::escape_graphql_string(&request_doc);
    gents_store::config_client::ConfigAccess::local_managed_agent(node.clone(), identity::Did::new(signer.did()).unwrap(), signer.as_ref()).unwrap().write("test.terminal_parent_with_retained_process", &format!(
        r#"mutation {{ update_AgentRequest(docID: "{escaped}", input: {{ lifecycle_state: "failed" }}) {{ _docID }} }}"#
    )).await.unwrap();
    let report = crate::call::lifecycle::ToolCallLifecycle::reconcile_terminal_parent_owned_tools_with_executions(&node, &hook.node_did, std::slice::from_ref(&signer), &registry).await.unwrap();
    assert_eq!(report.tool_calls_terminalized, 0);
    let row = fetch_tool_call_row(&hook, &session, "failed-handoff").await;
    assert_eq!(row["lifecycle_state"], transfer.terminal_state.as_str());
    crate::call::lifecycle::ToolCallLifecycle::reconcile_orphaned_background_tools(
        &node,
        &hook.node_did,
        std::slice::from_ref(&signer),
        &registry,
    )
    .await
    .unwrap();
    let row = fetch_tool_call_row(&hook, &session, "failed-handoff").await;
    assert_eq!(row["await_mode"], transfer.await_mode.as_str());
    assert_eq!(row["lifecycle_state"], transfer.terminal_state.as_str());
    let mut settling = crate::call::lifecycle::ToolCallLifecycle::load_by_doc_id_as(
        node.clone(),
        identity::Did::new(signer.did()).unwrap(),
        &doc,
        &hook.node_did,
        &session,
        Some(signer.did()),
    )
    .await
    .unwrap()
    .unwrap();
    settling
        .bind_agent_signer(signer.managed_agent_signer())
        .unwrap();
    registry.set_cancellation_reason("failed-handoff", &doc, "operator requested stop", false);
    assert!(matches!(
        registry.stop_native_process("failed-handoff", &doc).await,
        gents_session::exec::ProcessStopOutcome::Stopped
            | gents_session::exec::ProcessStopOutcome::AlreadyExited
    ));
    let (failed, count) =
        gents_store::config_client::ConfigApplyTxn::with_successful_mutation_failure_at(
            Some(1),
            settling.cancel_during_run_owned(CancelCause::UserCancelled, "operator requested stop"),
        )
        .await;
    assert_eq!(count, 1);
    assert!(failed.is_err());
    registry.retire_confirmed_stop("failed-handoff", &doc, failed.is_ok());
    let receipt =
        gents_lean_vocab::families::process_stop_failed_handoff_receipt::HandoffReceiptOutput {
            retire_before_commit: !registry.contains("failed-handoff", &doc).await,
        };
    crate::call::lifecycle::ToolCallLifecycle::reconcile_orphaned_background_tools(
        &node,
        &hook.node_did,
        std::slice::from_ref(&signer),
        &registry,
    )
    .await
    .unwrap();
    let row = fetch_tool_call_row(&hook, &session, "failed-handoff").await;
    assert_eq!(row["lifecycle_state"], "cancelled");
    assert_eq!(row["cancel_cause"], "userCancelled");
    assert!(!registry.contains("failed-handoff", &doc).await);
    process.finish().await;
    node.shutdown().await.expect("shut down test node");
    receipt
}

#[nuclei::test]
async fn confirmation_before_worker_release_keeps_typed_stop_receipt() {
    for case in gents_lean_vocab::families::process_stop_early_confirmation::cases::<
        String,
        String,
        gents_session::exec::ProcessStopOutcome,
    >() {
        let node_db = gents_store::test_support::TestStore::start(
            "confirmation-before-worker-release-keeps",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = node_db.node.clone();
        let hook = signed_hook(&node, FailurePolicy::default()).await;
        let session = hook.session_id().await.unwrap();
        let deadline = bind_interruptible_request(&hook, "early-confirm-parent", &session).await;
        let mut lifecycle = accepted_hook_tool_lifecycle(
            &hook,
            "early-confirm",
            "bash",
            "{}",
            deadline,
            gents_protocol::tool_call::AwaitMode::Foreground,
        )
        .await;
        lifecycle.start_running().await.unwrap();
        let doc = lifecycle.doc_id().unwrap().to_owned();
        let registry = hook.background_executions.clone();
        let token = CancellationToken::new();
        let reservation = registry
            .reserve("early-confirm".into(), doc.clone(), token.clone())
            .unwrap();
        let _recorder = registry.process_recorder("early-confirm", &doc);
        let execution = registry.lock_executions().get(&doc).unwrap().clone();
        *execution.recovery_lifecycle.lock().unwrap() = Some(lifecycle);
        execution
            .retained
            .store(true, std::sync::atomic::Ordering::SeqCst);
        reservation.disarm();
        registry.set_cancellation_reason("early-confirm", &doc, "operator requested stop", false);
        let stopping = nuclei::spawn({
            let registry = registry.clone();
            let doc = doc.clone();
            async move { registry.stop_native_process("early-confirm", &doc).await }
        });
        token.cancelled().await;
        execution.process_evidence.exited();
        assert!(registry.contains("early-confirm", &doc).await);
        execution.worker_release_tx.send_replace(true);
        case.check(
            gents_lean_vocab::families::process_stop_early_confirmation::EarlyConfirmationOutput {
                outcome: stopping.await,
            },
        );
        assert!(registry.contains("early-confirm", &doc).await);
        registry.recover_retained_foreground().await;
        let row = fetch_tool_call_row(&hook, &session, "early-confirm").await;
        assert_eq!(row["cancel_cause"], "userCancelled");
        assert!(!registry.contains("early-confirm", &doc).await);
        node.shutdown().await.expect("shut down test node");
    }
}

#[nuclei::test]
async fn interrupt_sweep_preserves_confirmed_timeout_intent() {
    for case in gents_lean_vocab::families::process_stop_interrupt_sweep::cases::<String, String>()
    {
        let node_db = gents_store::test_support::TestStore::start(
            "interrupt-sweep-preserves-confirmed-time",
            gents_session::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = node_db.node.clone();
        let hook = signed_hook(&node, FailurePolicy::default()).await;
        let session = hook.session_id().await.unwrap();
        let deadline = bind_interruptible_request(&hook, "timeout-first-parent", &session).await;
        let mut lifecycle = accepted_hook_tool_lifecycle(
            &hook,
            "timeout-first-sweep",
            "bash",
            "{}",
            deadline,
            gents_protocol::tool_call::AwaitMode::Foreground,
        )
        .await;
        lifecycle.start_running().await.unwrap();
        let doc = lifecycle.doc_id().unwrap().to_owned();
        hook.in_flight_lifecycles
            .lock()
            .await
            .insert("timeout-first-sweep".into(), lifecycle.clone());
        let registry = hook.background_executions.clone();
        let reservation = registry
            .reserve(
                "timeout-first-sweep".into(),
                doc.clone(),
                CancellationToken::new(),
            )
            .unwrap();
        let _recorder = registry.process_recorder("timeout-first-sweep", &doc);
        registry.set_stop_receipt("timeout-first-sweep", &doc, RetainedStopReceipt::Timeout);
        reservation.retain_stopped_worker(lifecycle, false);
        let entry = registry.lock_executions().get(&doc).unwrap().clone();
        entry.process_evidence.exited();
        registry.remember_confirmed_stop(&entry);
        hook.cancel_in_flight_tool_calls().await.unwrap();
        let row = fetch_tool_call_row(&hook, &session, "timeout-first-sweep").await;
        case.check(
            gents_lean_vocab::families::process_stop_interrupt_sweep::TimeoutOutput {
                preserve_timeout: row["lifecycle_state"] == "timedOut",
            },
        );
        assert!(!registry.contains("timeout-first-sweep", &doc).await);
        node.shutdown().await.expect("shut down test node");
    }
}
