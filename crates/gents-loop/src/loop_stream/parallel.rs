fn unique<T>(ids: &[T]) -> bool
where
    T: Eq,
{
    ids.iter()
        .enumerate()
        .all(|(index, id)| !ids[..index].contains(id))
}

fn fully_settled<T>(accepted: &[T], settled: &[T]) -> bool
where
    T: Eq,
{
    unique(accepted)
        && unique(settled)
        && accepted.len() == settled.len()
        && accepted.iter().all(|id| settled.contains(id))
}

fn ordered_indices<T>(accepted: &[T], settled: &[T]) -> Option<Vec<usize>>
where
    T: Eq,
{
    fully_settled(accepted, settled).then(|| {
        accepted
            .iter()
            .map(|id| {
                settled
                    .iter()
                    .position(|row| row == id)
                    .expect("complete settlement contains each call")
            })
            .collect()
    })
}

use super::{tool_dispatch, DynSessionHook, ToolCall, ToolCallHookAction, ToolDyn};
use crate::session_hook::ForegroundResult;
use crate::tool_call_lifecycle::runtime::{CurrentToolRuntimeContext, ToolOutcome};
use futures::{stream::FuturesUnordered, StreamExt};
use std::sync::Arc;

pub(super) struct BatchResult {
    pub call: ToolCall,
    pub internal_id: String,
    pub args: String,
    pub outcome: Option<ToolOutcome>,
    pub skipped: Option<String>,
    termination: Option<String>,
}

struct Admitted {
    call: ToolCall,
    internal_id: String,
    args: String,
    skipped: Option<String>,
}

#[inline(never)]
pub(super) async fn run_batch(
    calls: Vec<(ToolCall, String)>,
    tools: Arc<Vec<Box<dyn ToolDyn>>>,
    hook: Option<Arc<dyn DynSessionHook>>,
    scope: Option<CurrentToolRuntimeContext>,
    context: crate::tool::ToolCallEnvelope,
    token_limit: bool,
    handoff: Option<crate::rt::sync::mpsc::UnboundedSender<super::AdmissionWork>>,
) -> (Vec<BatchResult>, Option<String>) {
    let mut admitted = Vec::new();
    for (call, internal_id) in calls {
        let args = super::value_to_json_string(&call.function.arguments);
        let action = match hook.as_ref() {
            Some(hook) => match handoff.as_ref() {
                Some(handoff) => {
                    let (work, reply) = super::admission_work(
                        Arc::clone(hook),
                        call.function.name.clone(),
                        call.call_id.clone(),
                        internal_id.clone(),
                        args.clone(),
                        context.clone(),
                    );
                    if handoff.send(work).is_err() {
                        ToolCallHookAction::Terminate {
                            reason: "tool admission handoff closed".into(),
                        }
                    } else {
                        reply
                            .await
                            .unwrap_or_else(|_| ToolCallHookAction::Terminate {
                                reason: "tool admission handoff closed".into(),
                            })
                    }
                }
                None => {
                    hook.on_tool_call(
                        &call.function.name,
                        call.call_id.clone(),
                        &internal_id,
                        &args,
                        &context,
                    )
                    .await
                }
            },
            None => ToolCallHookAction::Continue,
        };
        match action {
            ToolCallHookAction::Terminate { reason } => {
                if let Some(hook) = hook.as_ref() {
                    for prior in &admitted {
                        let prior: &Admitted = prior;
                        if prior.skipped.is_none() {
                            let _ = hook
                                .on_tool_result(
                                    &prior.call.function.name,
                                    prior.call.call_id.clone(),
                                    &prior.internal_id,
                                    &prior.args,
                                    &ToolOutcome::Cancelled,
                                )
                                .await;
                        }
                    }
                }
                return (Vec::new(), Some(reason));
            }
            ToolCallHookAction::Skip { reason } => admitted.push(Admitted {
                call,
                internal_id,
                args,
                skipped: Some(reason),
            }),
            ToolCallHookAction::Continue => admitted.push(Admitted {
                call,
                internal_id,
                args,
                skipped: None,
            }),
        }
    }
    let admitted_ids: Vec<_> = admitted
        .iter()
        .map(|item| item.internal_id.clone())
        .collect();
    let accepted: Vec<_> = admitted
        .iter()
        .filter(|item| item.skipped.is_none())
        .map(|item| item.internal_id.clone())
        .collect();
    let batch_token = crate::rt::sync::CancellationToken::new();
    let mut pending: FuturesUnordered<crate::tool::BoxFuture<'static, BatchResult>> =
        FuturesUnordered::new();
    for item in admitted {
        let tools = tools.clone();
        let hook = hook.clone();
        let token = batch_token.clone();
        let scope = scope.clone();
        let context = context.clone();
        pending.push(Box::pin(async move {
            let Admitted {
                call,
                internal_id,
                args,
                skipped,
            } = item;
            if skipped.is_some() {
                return BatchResult {
                    call,
                    internal_id,
                    args,
                    outcome: None,
                    skipped,
                    termination: None,
                };
            }
            let live_output = match hook.as_ref() {
                Some(hook) => Some(hook.foreground_live_output_writer(&internal_id).await),
                None => None,
            };
            let session_id = match hook.as_ref() {
                Some(hook) => hook.session_id().await,
                None => None,
            };
            let effects = hook.as_ref().map(|hook| {
                Arc::new(tool_dispatch::EffectDispatcher {
                    tools: tools.clone(),
                    hook: hook.clone(),
                    parent_internal_id: internal_id.clone(),
                    depth: 0,
                    fatal: Default::default(),
                    ancestor_fatals: Vec::new(),
                    composed: Default::default(),
                })
            });
            let call_fn = tool_dispatch::foreground_call(tool_dispatch::ForegroundExecution {
                tools,
                name: call.function.name.clone(),
                args: args.clone(),
                live_output,
                session_id,
                effects: effects.clone(),
                scope,
                token_limit,
                batch_token: Some(token.clone()),
            });
            let execution = match hook.as_ref() {
                Some(hook) => {
                    hook.run_foreground_tool(
                        &call.function.name,
                        &internal_id,
                        &args,
                        call_fn,
                        &context,
                    )
                    .await
                }
                None => ForegroundResult::Settled(
                    call_fn(
                        crate::tool::ToolCallEnvelope::default()
                            .with_extensions(context.extensions().clone()),
                        None,
                    )
                    .await,
                ),
            };
            let (mut outcome, already_persisted) = match execution {
                ForegroundResult::Settled(outcome) => (outcome, false),
                ForegroundResult::Backgrounded(receipt) => (ToolOutcome::Completed(receipt), true),
            };
            let termination = if let Some(hook) = hook.as_ref().filter(|_| !already_persisted) {
                match tool_dispatch::settle_foreground(
                    hook.as_ref(),
                    effects.as_ref(),
                    &call.function.name,
                    call.call_id.clone(),
                    &internal_id,
                    &args,
                    &outcome,
                )
                .await
                {
                    crate::ToolResultHookAction::Continue => None,
                    crate::ToolResultHookAction::ReplaceOutcome(replaced) => {
                        outcome = *replaced;
                        None
                    }
                    crate::ToolResultHookAction::Terminate { reason } => {
                        token.cancel();
                        Some(reason)
                    }
                }
            } else {
                None
            };
            BatchResult {
                call,
                internal_id,
                args,
                outcome: Some(outcome),
                skipped: None,
                termination,
            }
        }));
    }
    let mut results = Vec::new();
    let mut termination = None;
    while let Some(result) = pending.next().await {
        if let Some(reason) = result.termination.as_ref() {
            termination.get_or_insert_with(|| reason.clone());
        }
        results.push(result);
    }
    let settled: Vec<_> = results
        .iter()
        .filter(|result| result.outcome.is_some())
        .map(|result| result.internal_id.clone())
        .collect();
    if !fully_settled(&accepted, &settled) {
        termination.get_or_insert_with(|| {
            "tool batch did not settle every accepted call exactly once".to_string()
        });
    }
    let observed_ids: Vec<_> = results
        .iter()
        .map(|result| result.internal_id.clone())
        .collect();
    if let Some(indices) = ordered_indices(&admitted_ids, &observed_ids) {
        let mut slots: Vec<_> = results.into_iter().map(Some).collect();
        results = indices
            .into_iter()
            .map(|index| slots[index].take().expect("unique settlement index"))
            .collect();
    } else {
        termination.get_or_insert_with(|| "tool batch cannot order its settlements".to_string());
    }
    (results, termination)
}

#[cfg(test)]
mod tests {
    use super::ordered_indices;
    use crate::tool_effects::parallel::read_prefix;

    #[test]
    fn read_prefix_matches_the_lean_model() {
        use gents_lean_vocab::families::parallel_dispatch_read_prefix as family;
        for case in family::cases::<String>() {
            let arguments: Vec<_> = case
                .input
                .calls
                .iter()
                .map(|call| call.key.to_string())
                .collect();
            let calls = case
                .input
                .calls
                .iter()
                .zip(&arguments)
                .map(|(call, arguments)| ("call", arguments.as_str(), call.footprint == "read"));
            let limit = usize::try_from(case.input.limit).unwrap();
            case.check(read_prefix(calls, limit) as u64);
        }
    }

    #[test]
    fn settlement_order_matches_the_lean_model() {
        use gents_lean_vocab::families::parallel_dispatch_batch_finish as family;
        for case in family::cases::<String>() {
            let settled = &case.input.settled;
            let ids: Vec<_> = settled.iter().map(|row| row.call).collect();
            let indices = ordered_indices(&case.input.accepted, &ids);
            case.check(family::BatchFinish {
                complete: indices.is_some(),
                ordered: indices.map(|indices| {
                    indices
                        .into_iter()
                        .map(|index| family::OrderedResult {
                            call: settled[index].call,
                            result: Some(settled[index].result),
                        })
                        .collect()
                }),
            });
        }
    }
}

#[cfg(test)]
mod control_tests {
    use super::*;
    use crate::test_support::doubles::{
        HeldFirstTool as HeldFirst, ParallelHook as Hook, ParallelProbeTool as Probe,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn calls(count: usize) -> Vec<(ToolCall, String)> {
        (0..count)
            .map(|id| {
                (
                    ToolCall {
                        id: id.to_string(),
                        call_id: Some(id.to_string()),
                        function: gents_protocol::message::ToolFunction {
                            name: "probe".into(),
                            arguments: serde_json::json!({"id": id}),
                        },
                        signature: None,
                        additional_params: None,
                        raw_arguments: None,
                    },
                    id.to_string(),
                )
            })
            .collect()
    }

    fn admissions(actions: &[String]) -> Vec<&'static str> {
        actions
            .iter()
            .map(|action| match action.as_str() {
                "run" => "run",
                "skip" => "skip",
                "terminate" => "terminate",
                other => panic!("unknown admission {other}"),
            })
            .collect()
    }

    #[nuclei::test(start_paused = true)]
    async fn ordered_admission_and_cancellation_settle_every_accepted_call() {
        use gents_lean_vocab::families::parallel_dispatch_admitted_calls as family;
        gents_lean_vocab::snapshot().await;
        for case in family::cases::<String>() {
            let actions = admissions(&case.input.actions);
            let terminate_result = case.input.result_terminates;
            let hook = Arc::new(Hook {
                actions: actions.clone(),
                settled: nuclei::sync::Mutex::new(Vec::new()),
                terminate_id: terminate_result.then_some(0),
                cancelled_terminates: false,
                cancel_token: false,
                request_tokens: Default::default(),
            });
            let count = Arc::new(AtomicUsize::new(0));
            let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(Probe {
                calls: count.clone(),
                pending_second: terminate_result,
            })]);
            let (results, termination) = nuclei::time::timeout(
                std::time::Duration::from_secs(60),
                run_batch(
                    calls(actions.len()),
                    tools,
                    Some(hook.clone() as Arc<dyn DynSessionHook>),
                    None,
                    crate::tool::ToolCallEnvelope::default(),
                    false,
                    None,
                ),
            )
            .await
            .expect("a terminated batch cancels its held calls and settles");
            let settled = hook.settled.lock().await.clone();
            let mut admitted = settled.iter().map(|row| row.0 as u64).collect::<Vec<_>>();
            admitted.sort_unstable();
            if termination.is_some() {
                assert!(settled.iter().any(|row| row.1));
            } else {
                assert_eq!(results.len(), actions.len());
            }
            case.check(family::AdmittedBatch {
                admitted,
                terminated: termination.is_some(),
            });
            if actions.contains(&"terminate") {
                assert_eq!(count.load(Ordering::SeqCst), 0);
            }
        }
    }
    #[nuclei::test]
    async fn relayed_batch_preserves_admission_order_and_skips() {
        let hook = Arc::new(Hook {
            actions: vec!["run", "skip", "run"],
            settled: nuclei::sync::Mutex::new(Vec::new()),
            terminate_id: None,
            cancelled_terminates: false,
            cancel_token: false,
            request_tokens: Default::default(),
        });
        let count = Arc::new(AtomicUsize::new(0));
        let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(Probe {
            calls: count.clone(),
            pending_second: false,
        })]);
        let (admission_tx, mut admission_rx) = nuclei::sync::mpsc::unbounded_channel();
        let (result_tx, result_rx) = nuclei::sync::oneshot::channel();
        let work = run_batch(
            calls(3),
            tools,
            Some(hook.clone() as Arc<dyn DynSessionHook>),
            None,
            crate::tool::ToolCallEnvelope::default(),
            false,
            Some(admission_tx),
        );
        let inner = async_stream::stream! {
            let mut work = std::pin::pin!(work);
            loop {
                nuclei::select! {
                    Some(work) = admission_rx.recv() => yield Ok(super::super::OwnedLoopItem::Admission(work)),
                    result = &mut work => { let _ = result_tx.send(result); break; }
                }
            }
        };
        let (_, compactions) = nuclei::sync::mpsc::unbounded_channel();
        let mut stream = Box::pin(super::super::drive_admissions(inner, compactions));
        assert!(stream.next().await.is_none());
        let (results, termination) = result_rx.await.unwrap();
        assert!(termination.is_none());
        assert_eq!(
            results
                .iter()
                .map(|row| row.internal_id.as_str())
                .collect::<Vec<_>>(),
            ["0", "1", "2"]
        );
        assert!(results[1].skipped.is_some());
        assert_eq!(count.load(Ordering::SeqCst), 2);
        let mut settled = hook.settled.lock().await.clone();
        settled.sort_unstable();
        assert_eq!(settled, [(0, false), (2, false)]);
    }

    #[nuclei::test(start_paused = true)]
    async fn later_termination_cancels_held_earlier_call() {
        use gents_lean_vocab::families::parallel_dispatch_stopped_batch as family;
        gents_lean_vocab::snapshot().await;
        for case in family::cases::<String>() {
            let hook = Arc::new(Hook {
                actions: vec!["run"; case.input.accepted.len()],
                settled: nuclei::sync::Mutex::new(Vec::new()),
                terminate_id: Some(1),
                cancelled_terminates: true,
                cancel_token: false,
                request_tokens: Default::default(),
            });
            let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(HeldFirst {
                entered: Arc::new(nuclei::sync::Notify::new()),
            })]);
            let (results, termination) = nuclei::time::timeout(
                std::time::Duration::from_secs(60),
                run_batch(
                    calls(case.input.accepted.len()),
                    tools,
                    Some(hook.clone() as Arc<dyn DynSessionHook>),
                    None,
                    crate::tool::ToolCallEnvelope::default(),
                    false,
                    None,
                ),
            )
            .await
            .expect("later termination cancels the held first call");
            assert_eq!(termination.as_deref(), Some("stopped"));
            assert_eq!(case.input.stop, "terminated");
            let settled = hook.settled.lock().await.clone();
            assert_eq!(settled, vec![(1, false), (0, true)]);
            let result_of = |call: u64| {
                let result = results
                    .iter()
                    .find(|result| result.internal_id == call.to_string())
                    .expect("every accepted call returns a result");
                match result.outcome.as_ref() {
                    Some(ToolOutcome::Cancelled) => 0,
                    Some(ToolOutcome::Completed(_)) => 10,
                    other => panic!("unexpected outcome: {other:?}"),
                }
            };
            let (durable, outstanding) = settled.split_at(case.input.settled.len());
            let durable: Vec<_> = durable.iter().map(|row| row.0 as u64).collect();
            assert_eq!(
                durable
                    .iter()
                    .map(|call| (*call, result_of(*call)))
                    .collect::<Vec<_>>(),
                case.input
                    .settled
                    .iter()
                    .map(|row| (row.call, row.result))
                    .collect::<Vec<_>>(),
                "the modeled state is a prefix of the observed settlements"
            );
            let returned: Vec<_> = results
                .iter()
                .map(|result| result.internal_id.parse::<u64>().unwrap())
                .collect();
            case.check(family::StoppedBatch {
                targets: outstanding
                    .iter()
                    .filter_map(|(call, cancelled)| cancelled.then_some(*call as u64))
                    .collect(),
                ordered: ordered_indices(&case.input.accepted, &durable).map(|_| {
                    returned
                        .iter()
                        .map(|call| family::OrderedResult {
                            call: *call,
                            result: Some(result_of(*call)),
                        })
                        .collect()
                }),
            });
            let request_tokens = hook.request_tokens.lock().await;
            assert_eq!(request_tokens.len(), 2);
            assert!(
                request_tokens.iter().all(|token| !token.is_cancelled()),
                "batch termination cancels its calls, not the request"
            );
        }
    }

    #[nuclei::test]
    async fn hook_dispatch_matches_the_lean_model() {
        for case in gents_lean_vocab::families::parallel_dispatch_hook_dispatch::cases::<String>() {
            let actions = admissions(&case.input.actions);
            let hook = Arc::new(Hook {
                actions: actions.clone(),
                settled: nuclei::sync::Mutex::new(Vec::new()),
                terminate_id: None,
                cancelled_terminates: false,
                cancel_token: case.input.hook_cancelled,
                request_tokens: Default::default(),
            });
            let count = Arc::new(AtomicUsize::new(0));
            let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(Probe {
                calls: count.clone(),
                pending_second: false,
            })]);
            let (results, termination) = run_batch(
                calls(actions.len()),
                tools,
                Some(hook.clone() as Arc<dyn DynSessionHook>),
                None,
                crate::tool::ToolCallEnvelope::default(),
                false,
                None,
            )
            .await;
            let mut settled = hook.settled.lock().await.clone();
            settled.sort_unstable();
            case.check(gents_lean_vocab::families::parallel_dispatch_hook_dispatch::HookBatch {
                started: count.load(Ordering::SeqCst) as u64,
                results: results.len() as u64,
                settled: settled
                    .into_iter()
                    .map(|(call, cancelled)| gents_lean_vocab::families::parallel_dispatch_hook_dispatch::SettledCall {
                        call: call as u64,
                        cancelled,
                    })
                    .collect(),
                terminated: termination.is_some(),
            });
        }
    }
}
