use std::sync::Arc;

use gents_inference::llm::message::UserContent;
use gents_loop::test_support::scripted_provider::ScriptedProvider;
use gents_loop::tool::ToolDyn;

use gents_inference::llm::message::Message;
use gents_loop::provider::streaming::{RawStreamingChoice, RawStreamingToolCall};

use gents_loop::loop_stream::*;

use gents::test_support::loop_stream::repeated_tool_failure::*;
use gents::test_support::loop_stream::tool_execution::*;
use gents::test_support::loop_stream::*;

#[nuclei::test]
async fn config_container_repairs_preserve_native_validation_and_the_invalid_budget() {
    let (db, hook, writer, mut lifecycle) = owned_test_hook_with_identity().await;
    let node = db.node.clone();
    let identity = db.node_identity.clone();
    let owner = identity.did().to_owned();
    let binding = gents_inference::test_support::install_test_agent(&node, &owner, "general").await;
    let agent_did = binding.agent_did.clone();
    let grants = gents_tools::surface::SelfConfigToolConfig {
        enabled: true,
        agent_did: agent_did.clone(),
        categories: ["profile".to_string()].into_iter().collect(),
        preview: true,
        no_lockout: false,
        ..Default::default()
    };
    let tools = gents_tools::builtin::self_config::build_self_config_tools(
        std::sync::Arc::default(),
        node.clone(),
        owner,
        Some(identity),
        &grants,
        Arc::new(gents_plugin_exec::executor::PluginExecutor::default()),
        Arc::new(gents_observe::triggers::task_run::TaskRuns),
    );
    let mut calls = (0..10)
        .map(|index| {
            RawStreamingChoice::ToolCall(RawStreamingToolCall::new(
                format!("config-repair-{index}"),
                "config".into(),
                serde_json::json!({
                    "argv": ["profile", "preview"],
                    "set": serde_json::json!({"display_name": format!("{{\"literal\":true,\"index\":{index}}}")}).to_string(),
                    "options": serde_json::json!({"agent": &agent_did}).to_string()
                }),
            ))
        })
        .collect::<Vec<_>>();
    calls.push(RawStreamingChoice::ToolCall(RawStreamingToolCall::new(
        "config-invalid-after-repair".into(),
        "config".into(),
        serde_json::json!({
            "argv": ["profile", "preview"],
            "set": serde_json::json!({"display_name": []}).to_string(),
            "options": serde_json::json!({"agent": &agent_did}).to_string()
        }),
    )));
    calls.push(RawStreamingChoice::FinalResponse(Default::default()));
    let model = scripted(vec![
        calls,
        vec![
            RawStreamingChoice::Message("done".into()),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
    ]);
    let collected = collect_owned_scripted_stream(
        run_loop_stream(
            model,
            Some(hook.clone()),
            TaggedMessage::unassociated(Message::user("preview profiles")),
            Vec::new(),
            Arc::new(tools),
            owned_config_for(4, &lifecycle),
        ),
        &hook,
        &writer,
        &mut lifecycle,
        gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
    )
    .await;
    assert!(collected.error.is_none(), "{:?}", collected.error);
    assert_eq!(collected.tool_results.len(), 11);
    let rows = tool_call_rows(&lifecycle.access().unwrap()).await;
    assert_eq!(rows.len(), 11);
    for (index, result) in collected.tool_results.iter().enumerate().take(10) {
        let row = rows
            .iter()
            .find(|row| row["tool_call_id"] == format!("config-repair-{index}"))
            .unwrap();
        assert_eq!(row["lifecycle_state"], "completed", "{result}");
    }
    let refused = rows
        .iter()
        .find(|row| row["tool_call_id"] == "config-invalid-after-repair")
        .unwrap();
    assert_eq!(refused["lifecycle_state"], "failed");
    assert!(
        collected.tool_results[10].contains("display_name"),
        "{}",
        collected.tool_results[10]
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn managed_terminal_tool_result_terminates_loop() {
    let (_db, hook, writer, mut lifecycle) = owned_test_hook().await;
    let prompt = Message::user("run the slow tool");

    let tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(FixedTool {
        name: "echo".to_string(),
        output: "unreachable".to_string(),
    })];
    let model = scripted(vec![echo_tool_turn()]);
    let mut config = owned_config(4);
    config.tool_context = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
        Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
        nuclei::sync::CancellationToken::new(),
    )
    .call();
    let stream = run_loop_stream(
        model,
        Some(hook.clone()),
        TaggedMessage::unassociated(prompt),
        Vec::new(),
        Arc::new(tools),
        config,
    );

    let collected = Box::pin(collect_owned_scripted_stream(
        stream,
        &hook,
        &writer,
        &mut lifecycle,
        gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
    ))
    .await;

    let error = collected
        .error
        .as_deref()
        .expect("stream should end with a terminal error");
    assert!(
        error.contains("PromptCancelled"),
        "expected the typed PromptCancelled terminal; got {error}"
    );
    assert!(
        error.contains("tool call deadline exceeded"),
        "expected the precise managed-timeout reason; got {error}"
    );
}

#[nuclei::test]
async fn tool_call_turn_executes_threads_result_and_completes() {
    let (_db, hook, writer, mut lifecycle) = owned_test_hook().await;
    let prompt = Message::user("use the echo tool");
    // Large enough that its stub saves bytes: a smaller output stays verbatim.
    let echoed = format!("ECHOED {}", "e".repeat(512));

    let model = echo_turn_model();
    let stream = run_loop_stream(
        model.clone(),
        Some(hook.clone()),
        TaggedMessage::unassociated(prompt),
        Vec::new(),
        Arc::new(echo_tools(&echoed)),
        owned_config_for(4, &lifecycle),
    );
    let collected = collect_owned_scripted_stream(
        stream,
        &hook,
        &writer,
        &mut lifecycle,
        gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
    )
    .await;
    assert!(collected.error.is_none(), "{:?}", collected.error);
    assert_eq!(collected.tool_results, vec![echoed]);
    assert_eq!(collected.final_text.as_deref(), Some("done"));

    let dispatched = model.histories();
    let fresh_result = dispatched[1]
        .iter()
        .find_map(|message| match message {
            Message::User { content } => content.iter().find_map(|item| match item {
                UserContent::ToolResult(result) => Some(result),
                _ => None,
            }),
            _ => None,
        })
        .expect("the next provider dispatch carries the fresh tool result");
    assert!(
        tool_result_text(&fresh_result.content[0]).contains("ECHOED"),
        "fresh result must reach the next dispatch intact below threshold"
    );

    let durable_stub = durable_tool_result_text(&lifecycle).await;
    assert!(durable_stub.contains("full output: sessions"));
    assert!(durable_stub.contains("\"argv\":[\"output\"]"));
    assert!(durable_stub.contains("\"call_id\":\"call-1\""));
    assert!(!durable_stub.contains("ECHOED"));

    let resp = agent_response(
        &lifecycle.access().unwrap(),
        "query { AgentToolCall { _docID tool_name lifecycle_state } }",
    )
    .await;
    assert!(
        !resp.has_errors(),
        "AgentToolCall query failed: {:?}",
        resp.errors
    );
    let rows = resp
        .data
        .as_ref()
        .and_then(|data| data.get("AgentToolCall"))
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        rows.iter().any(|row| {
            row.get("tool_name").and_then(|value| value.as_str()) == Some("echo")
                && row.get("lifecycle_state").and_then(|value| value.as_str()) == Some("completed")
        }),
        "expected a completed echo tool call; rows: {rows:?}"
    );
    let tool_doc_id = rows
        .iter()
        .find(|row| row["tool_name"] == "echo")
        .and_then(|row| row["_docID"].as_str())
        .unwrap();
    let output = agent_tool_output(&lifecycle, tool_doc_id).await;
    assert!(output.contains("ECHOED"));
}

/// A small tool output stays verbatim in the durable history a later
/// request sees: its stub would be larger than the output.
#[nuclei::test]
async fn small_tool_output_stays_verbatim_in_the_durable_view() {
    let (_db, hook, writer, mut lifecycle) = owned_test_hook().await;
    let stream = run_loop_stream(
        echo_turn_model(),
        Some(hook.clone()),
        TaggedMessage::unassociated(Message::user("use the echo tool")),
        Vec::new(),
        Arc::new(echo_tools("ECHOED")),
        owned_config_for(4, &lifecycle),
    );
    let collected = collect_owned_scripted_stream(
        stream,
        &hook,
        &writer,
        &mut lifecycle,
        gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
    )
    .await;
    assert!(collected.error.is_none(), "{:?}", collected.error);
    assert_eq!(collected.tool_results, vec!["ECHOED".to_string()]);

    assert_eq!(durable_tool_result_text(&lifecycle).await, "ECHOED");
}

/// One echo call, then a final answer.
fn echo_turn_model() -> ScriptedProvider {
    scripted(vec![
        vec![
            RawStreamingChoice::ToolCall(RawStreamingToolCall::new(
                "call-1".to_string(),
                "echo".to_string(),
                serde_json::json!({}),
            )),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            RawStreamingChoice::Message("done".to_string()),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
    ])
}

fn echo_tools(output: &str) -> Vec<Box<dyn ToolDyn>> {
    vec![Box::new(EchoTool {
        name: "echo".to_string(),
        output: output.to_string(),
    })]
}

/// The text of the session's tool result in the provider view a later
/// request builds from durable history.
async fn durable_tool_result_text(
    lifecycle: &gents_session::request::lifecycle::RequestLifecycle,
) -> String {
    let persisted = gents_session::session::load_history_with_access(
        &lifecycle.access().unwrap(),
        &lifecycle.request().session_id,
        &lifecycle.request().node_did,
        lifecycle.request().requester_did.as_deref(),
    )
    .await
    .expect("load persisted session history");
    let persisted_view = gents_loop::loop_stream::provider_view_tagged(
        persisted
            .into_iter()
            .map(gents_loop::loop_stream::TaggedMessage::unassociated)
            .collect(),
    )
    .expect("project durable history for a later request");
    let durable_result = persisted_view
        .iter()
        .flat_map(|row| match &row.message {
            Message::User { content } => content.iter().collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .find_map(|item| match item {
            UserContent::ToolResult(result) => Some(result),
            _ => None,
        })
        .expect("persisted tool result remains represented in provider history");
    tool_result_text(&durable_result.content[0]).to_string()
}

fn rejected_notice(text: &str) -> String {
    if text.contains("__gents_tool_lifecycle__") {
        return "leaked internal marker".into();
    }
    let Some((_, rest)) = text.split_once("arguments were rejected (") else {
        return format!("no rejection notice: {text}");
    };
    match rest.split_once(')').map(|(kind, _)| kind) {
        Some("malformed") => "malformed",
        Some("truncated") => "truncated",
        Some("unknown field") => "unknown_field",
        Some("missing field") => "missing_field",
        Some("wrong type") => "wrong_type",
        Some("schema mismatch") => "schema",
        _ => "unrecognised",
    }
    .into()
}

#[nuclei::test]
async fn refused_tool_arguments_reach_the_model_and_the_row_as_the_lean_model_records_them() {
    for case in gents_lean_vocab::families::argument_failure_refusal::cases::<String, String>() {
        let arguments = match case.input.failure.as_str() {
            "syntax" => serde_json::Value::String("{\"report_type\":?}".into()),
            "unknown_field" => {
                serde_json::json!({"report_type": "steward", "findings": [], "extra": true})
            }
            "missing_field" => serde_json::json!({"report_type": "steward"}),
            "wrong_type" => serde_json::json!({"report_type": "steward", "findings": "none"}),
            other => panic!("no arguments for {other}"),
        };
        let (_db, hook, writer, mut lifecycle) = owned_test_hook().await;
        let model = scripted(vec![
            vec![
                RawStreamingChoice::ToolCall(RawStreamingToolCall::new(
                    "call-1".to_string(),
                    "post_status".to_string(),
                    arguments,
                )),
                RawStreamingChoice::FinalResponse(Default::default()),
            ],
            vec![
                RawStreamingChoice::Message("ok".to_string()),
                RawStreamingChoice::FinalResponse(Default::default()),
            ],
        ]);
        let tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(StrictArgsTool)];
        let stream = run_loop_stream(
            model,
            Some(hook.clone()),
            TaggedMessage::unassociated(Message::user("post a status report")),
            Vec::new(),
            Arc::new(tools),
            owned_config_for(4, &lifecycle),
        );
        let collected = collect_owned_scripted_stream(
            stream,
            &hook,
            &writer,
            &mut lifecycle,
            gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
        )
        .await;
        let notice = collected.tool_results.join("\n");
        let rows = tool_call_rows_named(&lifecycle.access().unwrap(), "post_status").await;
        assert_eq!(rows.len(), 1, "{:?}: {rows:?}", case.input);
        case.check(
            gents_lean_vocab::families::argument_failure_refusal::RefusalOutput {
                notice: rejected_notice(&notice),
                names_field: notice.contains("missing field `findings`")
                    || notice.contains("unknown field `extra`"),
                lifecycle_state: rows[0]["lifecycle_state"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                failure_class: rows[0]["tool_failure_class"].as_str().map(str::to_owned),
                ends_request: collected.error.is_some(),
            },
        );
    }
}

async fn tool_call_rows_named(
    reader: &gents_store::config_client::ConfigAccess,
    tool_name: &str,
) -> Vec<serde_json::Value> {
    tool_call_rows_with_names(reader)
        .await
        .into_iter()
        .filter(|row| row["tool_name"] == tool_name)
        .collect()
}

async fn tool_call_rows_with_names(
    reader: &gents_store::config_client::ConfigAccess,
) -> Vec<serde_json::Value> {
    let response = agent_response(
        reader,
        "query { AgentToolCall { tool_name lifecycle_state tool_failure_class } }",
    )
    .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    response
        .data
        .as_ref()
        .and_then(|data| data.get("AgentToolCall"))
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default()
}

#[nuclei::test]
async fn composed_children_outlast_the_guest_clock_and_fail_without_ending_the_parent() {
    let (db, hook, writer, mut lifecycle) = owned_test_hook().await;
    let node = db.node.clone();
    let request = serde_json::json!({"tool_calls": {"requests": [
        {"id": "slow", "tool_name": "slow", "arguments": {}},
        {"id": "late", "tool_name": "late", "arguments": {}}]}});
    let (home, record) = gents_pack::plugin::test_fixtures::installed_plugin(
        &gents_pack::plugin::test_fixtures::asking_plugin_wat(
            "tool_calls",
            "tool_results",
            &request,
            false,
        ),
        None,
    );
    let base = std::time::Instant::now();
    let offset_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let clock_offset = Arc::clone(&offset_ms);
    let advance_offset = Arc::clone(&offset_ms);
    let plugin = gents_plugin_exec::tool::PluginTool::resolve(
        Arc::new(
            gents_plugin_exec::executor::PluginExecutor::new(Some(home.path().to_owned()))
                .with_clock_for_test(Arc::new(move || {
                    base + std::time::Duration::from_millis(
                        clock_offset.load(std::sync::atomic::Ordering::Acquire),
                    )
                })),
        ),
        &gents_documents::PluginToolRef {
            tool_calls: true,
            plugin: "team/plugin".into(),
            digest: Some(record.digest.clone()),
            input_fields: Vec::new(),
            job: None,
        },
        None,
    )
    .unwrap();
    let tools: Vec<Box<dyn ToolDyn>> = vec![
        Box::new(plugin),
        Box::new(ComposedChild {
            name: "slow",
            on_slow: Some(Arc::new(move || {
                let step = u64::try_from(
                    (gents_pack::plugin::PluginBudget::default().wall_clock
                        + std::time::Duration::from_secs(1))
                    .as_millis(),
                )
                .expect("wall clock advance fits in u64 ms");
                advance_offset.fetch_add(step, std::sync::atomic::Ordering::AcqRel);
            })),
        }),
        Box::new(ComposedChild {
            name: "late",
            on_slow: None,
        }),
    ];
    let mut config = owned_config(4);
    config.tool_context = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
        Some(gents_store::test_support::unreached_deadline_at()),
        nuclei::sync::CancellationToken::new(),
    )
    .call();
    let stream = run_loop_stream(
        scripted(plugin_call_then_text_turns()),
        Some(hook.clone()),
        TaggedMessage::unassociated(Message::user("compose")),
        Vec::new(),
        Arc::new(tools),
        config,
    );
    let collected = Box::pin(collect_owned_scripted_stream(
        stream,
        &hook,
        &writer,
        &mut lifecycle,
        gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
    ))
    .await;
    assert!(collected.error.is_none(), "{:?}", collected.error);
    assert_eq!(collected.final_text.as_deref(), Some("seen"));
    let output: serde_json::Value = serde_json::from_str(&collected.tool_results[0]).unwrap();
    assert_eq!(
        output["tool_results"]["slow"]["result"], "slow done",
        "{output}"
    );
    assert_eq!(
        output["tool_results"]["late"]["error"],
        "late timed out after 50ms"
    );
    let rows = agent_response(
        &lifecycle.access().unwrap(),
        "query { AgentToolCall { tool_name lifecycle_state } }",
    )
    .await;
    let rows = rows.data.unwrap()["AgentToolCall"].clone();
    for (name, state) in [
        ("plugin", "completed"),
        ("slow", "completed"),
        ("late", "failed"),
    ] {
        assert!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|row| row["tool_name"] == name && row["lifecycle_state"] == state),
            "{name} {state}: {rows}"
        );
    }
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_plugin_call_reaches_ask() {
    let (db, hook, writer, mut lifecycle) = owned_test_hook_with_identity().await;
    let node = db.node.clone();
    let owner = db.node_identity.did().to_owned();
    let binding = gents_inference::test_support::install_test_agent(&node, &owner, "general").await;
    let runtime = gents_store::test_support::held_runtime_identity(&owner);
    let agent = gents_store::identity::resolve_agent_identity(&runtime, &binding).unwrap();
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did()).unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    let mut tools: Vec<Box<dyn ToolDyn>> = vec![Box::new(
        gents_session::session::question::AskTool::new(node.clone(), access.clone()),
    )];
    let request = serde_json::json!({"tool_calls": {"requests": [
        {"id": "built_in", "tool_name": "ask", "arguments": {
            "title": "Probe",
            "question": {"prompt": "Which?", "options": [
                {"id": "a", "label": "A"}, {"id": "b", "label": "B"}]}}},
        {"id": "absent", "tool_name": "absent", "arguments": {}}]}});
    let (home, record) = gents_pack::plugin::test_fixtures::installed_plugin(
        &gents_pack::plugin::test_fixtures::asking_plugin_wat(
            "tool_calls",
            "tool_results",
            &request,
            false,
        ),
        None,
    );
    let plugin = gents_plugin_exec::tool::PluginTool::resolve(
        Arc::new(gents_plugin_exec::executor::PluginExecutor::new(Some(
            home.path().to_owned(),
        ))),
        &gents_documents::PluginToolRef {
            tool_calls: true,
            plugin: "team/plugin".into(),
            digest: Some(record.digest.clone()),
            input_fields: Vec::new(),
            job: None,
        },
        None,
    )
    .unwrap();
    tools.push(Box::new(plugin));
    let claimed = lifecycle.request().clone();
    let tools = gents_loop::tool::bind_request_tools(
        Arc::new(tools),
        gents_loop::tool::ToolRequestContext {
            request_id: claimed.request_id.clone(),
            request_doc_id: claimed.doc_id.clone(),
            node_did: claimed.node_did.clone(),
            agent_did: agent.did().to_owned(),
            session_id: claimed.session_id.clone(),
            caused_by_source_doc_id: None,
            admitted_client: Some(gents_loop::tool::AdmittedClientContext {
                signer_did: owner.clone(),
                request_doc_id: claimed.doc_id.clone(),
                session_doc_id: String::new(),
                agent_doc_id: String::new(),
            }),
            withhold_ask: false,
        },
    );
    let collected = Box::pin(collect_owned_scripted_stream(
        run_loop_stream(
            scripted(plugin_call_then_text_turns()),
            Some(hook.clone()),
            TaggedMessage::unassociated(Message::user("compose")),
            Vec::new(),
            tools,
            owned_config_for(4, &lifecycle),
        ),
        &hook,
        &writer,
        &mut lifecycle,
        gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
    ))
    .await;
    assert!(collected.error.is_none(), "{:?}", collected.error);
    let output: serde_json::Value = serde_json::from_str(&collected.tool_results[0]).unwrap();
    let refusal = gents_loop::tool_policy::presentation::AdmissionRefusal::Unavailable {
        name: "absent".into(),
    }
    .to_string();
    let asked = &output["tool_results"]["built_in"]["result"];
    assert_eq!(asked["outcome"], "asked", "{output}");
    let filed = access
        .read(
            &gents_protocol::document_query::Query::select(
                gents_protocol::document_query::Selection::all()
                    .field(gents_protocol::document_query::fields::question::DOC_ID),
            )
            .render(),
        )
        .await
        .unwrap();
    let filed: Vec<gents_protocol::row::QuestionRow> =
        serde_json::from_value(filed["data"]["Question"].clone()).unwrap();
    let [question] = filed.as_slice() else {
        panic!("one question filed: {filed:?}")
    };
    assert_eq!(question.addressee_did, owner);
    assert_eq!(asked["question"]["doc_id"], question.doc_id);
    assert!(
        output["tool_results"]["absent"]["error"]
            .as_str()
            .is_some_and(|error| error.contains(&refusal)),
        "{output}"
    );
    let rows = tool_call_rows_named(&lifecycle.access().unwrap(), "ask").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_script_that_stops_mid_child_settles_the_child_and_the_request_finishes() {
    let (db, hook, writer, mut lifecycle) = owned_test_hook().await;
    let node = db.node.clone();
    let tools: Vec<Box<dyn ToolDyn>> = {
        let started = Arc::new(nuclei::sync::Notify::new());
        vec![
            Box::new(StoppingParent(started.clone())),
            Box::new(Stall(started)),
        ]
    };
    let mut config = owned_config(4);
    config.tool_context = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
        Some(gents_store::test_support::unreached_deadline_at()),
        nuclei::sync::CancellationToken::new(),
    )
    .call();
    let stream = run_loop_stream(
        scripted(plugin_call_then_text_turns()),
        Some(hook.clone()),
        TaggedMessage::unassociated(Message::user("compose")),
        Vec::new(),
        Arc::new(tools),
        config,
    );
    let collected = Box::pin(collect_owned_scripted_stream(
        stream,
        &hook,
        &writer,
        &mut lifecycle,
        gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
    ))
    .await;
    assert!(collected.error.is_none(), "{:?}", collected.error);
    assert_eq!(collected.final_text.as_deref(), Some("seen"));
    let rows = lifecycle
        .access()
        .unwrap()
        .execute("query { AgentToolCall { tool_name lifecycle_state cancel_cause } }")
        .await
        .unwrap();
    let rows = rows["data"]["AgentToolCall"].as_array().unwrap().clone();
    let state = |name: &str| {
        rows.iter()
            .find(|row| row["tool_name"] == name)
            .map(|row| row["lifecycle_state"].as_str().unwrap().to_owned())
    };
    assert_eq!(state("stall").as_deref(), Some("cancelled"), "{rows:?}");
    assert_eq!(state("plugin").as_deref(), Some("failed"), "{rows:?}");
    // With the child still running, normal completion is refused with ForegroundRunning.
    let selection = writer.terminal_output(&lifecycle.request().doc_id).await;
    lifecycle
        .terminalize_owned(
            gents_session::request::lifecycle::RequestTerminalOutcome::Completed,
            selection,
            None,
        )
        .await
        .expect("the request completes once its script's child is settled");
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn parallel_native_reads_publish_distinct_bound_unchanged_receipts() {
    let (db, hook, writer, mut lifecycle) = owned_test_hook_with_identity().await;
    let node = db.node.clone();
    let identity = db.node_identity.clone();
    assert_eq!(node.node_identity_did(), Some(identity.did()));
    assert_eq!(lifecycle.request().node_did, identity.did());
    let root = tempfile::tempdir().unwrap();
    nuclei::fs::write(root.path().join("a.txt"), "alpha")
        .await
        .unwrap();
    nuclei::fs::write(root.path().join("b.txt"), "beta")
        .await
        .unwrap();
    let tools = gents_tools::native::ToolSet::builder()
        .read_root(root.path())
        .read_file()
        .build()
        .build_native_tools()
        .unwrap();
    let model = scripted(vec![
        vec![
            RawStreamingChoice::ToolCall(RawStreamingToolCall::new(
                "read-a".into(),
                "read".into(),
                serde_json::json!({"path":"a.txt"}),
            )),
            RawStreamingChoice::ToolCall(RawStreamingToolCall::new(
                "read-b".into(),
                "read".into(),
                serde_json::json!({"path":"b.txt"}),
            )),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
        vec![
            RawStreamingChoice::Message("done".into()),
            RawStreamingChoice::FinalResponse(Default::default()),
        ],
    ]);
    let stream = run_loop_stream(
        model,
        Some(hook.clone()),
        TaggedMessage::unassociated(Message::user("read both")),
        Vec::new(),
        Arc::new(tools),
        owned_config_for(4, &lifecycle),
    );
    let collected = collect_owned_scripted_stream(
        stream,
        &hook,
        &writer,
        &mut lifecycle,
        gents_loop::provider_input::ProviderInputProfile::OpenAiChatCompletions,
    )
    .await;
    assert!(collected.error.is_none(), "{:?}", collected.error);
    let rows = lifecycle.access().unwrap().execute("{ AgentToolCall { _docID tool_name lifecycle_state } ToolFileInventory { tool_call_doc_id request_doc_id verified_unchanged } }").await.unwrap();
    let calls: Vec<_> = rows["data"]["AgentToolCall"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["tool_name"] == "read")
        .collect();
    let receipts = rows["data"]["ToolFileInventory"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    for call in calls {
        assert_eq!(call["lifecycle_state"], "completed");
        let matches: Vec<_> = receipts
            .iter()
            .filter(|receipt| receipt["tool_call_doc_id"] == call["_docID"])
            .collect();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["request_doc_id"], lifecycle.request().doc_id);
        assert_eq!(matches[0]["verified_unchanged"], true);
    }
    node.shutdown().await.expect("node shutdown");
}

#[path = "owned_loop/repeated_success.rs"]
mod repeated_success;
