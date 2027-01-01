#[nuclei::test(threads = 4)]
async fn invalid_tool_progress_composition_drives_owned_loop() {
    let cases = gents_lean_vocab::families::invalid_tool_progress_contracts_composed::cases::<
        String,
        String,
        String,
    >();
    let handles: Vec<_> = shard_cases(cases, CASES_AT_ONCE)
        .into_iter()
        .map(|shard| {
            nuclei::spawn(async move {
                let store = OwnedLoopStore::start().await;
                for case in shard {
                    let (hook, writer, mut lifecycle) =
                        store.claim_request(FailurePolicy::default()).await;
                    let request_id = lifecycle.request().request_id.clone();
                    let name = case.input.name.clone();
                    let mut turns = case
                        .input
                        .outcomes
                        .iter()
                        .enumerate()
                        .map(|(index, outcome)| {
                            let fixture = match outcome.as_str() {
                                "invalid_arguments" => "invalidArguments",
                                "policy_denied" => "policyDenied",
                                "unknown_tool" => "unknownTool",
                                "success" => "success",
                                "ordinary_failure" => "ordinaryFailure",
                                other => panic!("{name}: no fixture outcome for {other}"),
                            };
                            vec![
                                invalid_progress_call(index, fixture),
                                RawStreamingChoice::FinalResponse(Default::default()),
                            ]
                        })
                        .collect::<Vec<_>>();
                    turns.push(vec![
                        RawStreamingChoice::Message("done".into()),
                        RawStreamingChoice::FinalResponse(Default::default()),
                    ]);
                    let model = scripted(turns);
                    let mut config = owned_config_for(64, &lifecycle);
                    config.max_invalid_tool_calls = case.input.max_invalid_tool_calls.map_or(
                        gents_loop::loop_stream::DEFAULT_MAX_INVALID_TOOL_CALLS,
                        |limit| usize::try_from(limit).unwrap(),
                    );
                    let stream = run_loop_stream(
                        model.clone(),
                        Some(hook.clone()),
                        TaggedMessage::unassociated(Message::user("exercise typed outcomes")),
                        Vec::new(),
                        Arc::new(vec![Box::new(InvalidProgressProbe) as Box<dyn ToolDyn>]),
                        config,
                    );
                    let collected = collect_owned_scripted_stream(
                        stream,
                        &hook,
                        &writer,
                        &mut lifecycle,
                        gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
                    )
                    .await;
                    let ending = collected.error.as_deref().map(|error| {
                        if error.contains("invalid_tool_call_budget_exhausted:") {
                            "invalid_exhausted".to_string()
                        } else if error.contains(REPEATED_TOOL_FAILURE_PREFIX) {
                            "repeated_failure".to_string()
                        } else {
                            panic!("{name}: unexpected loop error {error}")
                        }
                    });
                    let calls = model.requests().len() - usize::from(ending.is_none());
                    let actions = (0..calls.max(collected.tool_results.len()))
                        .map(|index| match collected.tool_results.get(index) {
                            Some(result) if result.contains("repeated_tool_call_not_run") => {
                                "suppress".to_string()
                            }
                            Some(_) => "dispatch".to_string(),
                            None => "stop".to_string(),
                        })
                        .collect::<Vec<_>>();
                    let rows =
                        tool_call_rows_for_request(&lifecycle.access().unwrap(), &request_id).await;
                    let answered_rows = (0..collected.tool_results.len())
                        .map(|index| {
                            rows.iter()
                                .find(|row| {
                                    row["tool_call_id"] == format!("invalid-progress-{index}")
                                })
                                .unwrap_or_else(|| panic!("{name}: missing durable row {index}"))
                        })
                        .collect::<Vec<_>>();
                    assert!(answered_rows.iter().all(|row| matches!(
                        row["lifecycle_state"].as_str(),
                        Some("completed" | "failed")
                    )));
                    for (index, row) in answered_rows.iter().enumerate() {
                        let output =
                            agent_tool_output(&lifecycle, row["_docID"].as_str().unwrap()).await;
                        assert!(
                            !output.is_empty(),
                            "{name}: canonical output for {index} must not be empty"
                        );
                    }
                    case.check(
                        gents_lean_vocab::families::invalid_tool_progress_contracts_composed::ComposedOutput {
                            composed_actions: actions,
                            composed_ending: ending,
                        },
                    );
                }
                store.shutdown().await;
            })
        })
        .collect();
    for handle in handles {
        handle.await;
    }
}
