use gents_protocol::row::AgentRequestRow;
use gents_session::request::lifecycle::terminal_tools::*;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

async fn account_request_tools(
    access: &ConfigAccess,
    request_doc: &str,
    session: &str,
    generation: &str,
    normal: bool,
) -> anyhow::Result<()> {
    let request_doc = request_doc.to_owned();
    let session = session.to_owned();
    let generation = generation.to_owned();
    access
        .transact_write("test.plugin_child_accounting", |txn| {
            let request_doc = request_doc.clone();
            let session = session.clone();
            let generation = generation.clone();
            Box::pin(async move {
                let response = txn
                    .execute(&format!(
                        r#"{{ AgentRequest(docID: "{}") {{ {} }} }}"#,
                        escape_graphql_string(&request_doc),
                        gents_protocol::row::AGENT_REQUEST_FIELDS,
                    ))
                    .await?;
                let request: AgentRequestRow =
                    serde_json::from_value(response["data"]["AgentRequest"][0].clone())?;
                // Transcript rows are scoped by the request's node and
                // requester, not by the Agent that reads them.
                let node_did = request
                    .node_did
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("request has no node"))?;
                let requester = request.requester_did.clone();
                let headers = gents_session::session::load_request_headers_in_txn(
                    txn,
                    &session,
                    &node_did,
                    requester.as_deref(),
                    &request_doc,
                )
                .await?;
                let mut reader = gents_session::session::TxnCanonicalReader::new(
                    txn,
                    &node_did,
                    requester.as_deref(),
                );
                reader.observe_headers(&headers);
                account_tools_in_txn(
                    txn,
                    &mut reader,
                    &request,
                    &headers,
                    &generation,
                    normal,
                    &chrono::Utc::now().to_rfc3339(),
                )
                .await
            })
        })
        .await
}

#[nuclei::test]
async fn generated_plugin_child_request_accounting_matches_execution_owner() {
    for case in gents_lean_vocab::families::plugin_effects_child_accounting::cases() {
        let name = case.input.name.as_str();
        let (fixture, request_owner) =
            gents_toolcalls::call::lifecycle::admission_fixture::published_admission_with_owner(
                gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmissionOptions {
                    name: format!("account-{name}"),
                    composition: gents_observe::lifecycle_hooks::composition(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmission {
            node,
            path,
            tool: mut parent,
            ..
        } = fixture;
        if name.starts_with("background_parent") {
            parent.background().await.unwrap();
        }
        let mut child = parent
            .admit_plugin_effect(1, "fixture_effect", "{}")
            .await
            .unwrap();
        if !name.contains("pending") {
            child.start_running().await.unwrap();
        }
        if name.starts_with("timed_out") {
            child.timeout().await.unwrap();
        } else if name.starts_with("completed") {
            child
                .complete_raw_with_presentation(
                    "child done",
                    "child done",
                    gents_protocol::output::PayloadPresentation::Full,
                )
                .await
                .unwrap();
        }
        let child_doc = child.doc_id().unwrap().to_owned();
        let generation = parent.execution_generation().unwrap().to_owned();
        let request_doc = parent.request_doc_id().unwrap().to_owned();
        let session = parent.session_id().to_owned();
        if !case.input.exceptional {
            parent
                .complete("parent completed before child")
                .await
                .unwrap();
        }
        let access = ConfigAccess::local_with_optional_agent_signer(
            node.clone(),
            request_owner.actor_did().unwrap(),
            request_owner.managed_agent_signer(),
        )
        .unwrap();
        let accounted = account_request_tools(
            &access,
            &request_doc,
            &session,
            &generation,
            !case.input.exceptional,
        )
        .await;
        let response = access.execute(&format!(
                r#"{{ AgentToolCall(docID: "{}") {{ lifecycle_state started_at stuck_since terminal_output }} }}"#,
                escape_graphql_string(&child_doc),
            )).await.unwrap();
        let row = response["data"]["AgentToolCall"][0].clone();
        let normal_ready = if case.input.exceptional {
            accounted.unwrap();
            account_request_tools(&access, &request_doc, &session, &generation, true)
                .await
                .is_ok()
        } else {
            accounted.is_ok()
        };
        case.check(
            gents_lean_vocab::families::plugin_effects_child_accounting::AccountingOutput {
                state: row["lifecycle_state"].as_str().unwrap().to_owned(),
                started: !row["started_at"].is_null(),
                stuck: !row["stuck_since"].is_null(),
                terminal_output: !row["terminal_output"].is_null(),
                normal_ready,
            },
        );
        drop(request_owner);
        node.shutdown().await.expect("shut down test node");
        let _ = std::fs::remove_dir_all(path);
    }
}

struct ForgedEffectSpec<'a> {
    parent_doc: &'a str,
    ordinal: u32,
    tool_name: &'a str,
    arguments: &'a str,
    lifecycle_state: &'a str,
    request_doc: &'a str,
    session_id: &'a str,
    node_did: &'a str,
    requester_did: Option<&'a str>,
    message_sequence: u32,
    deadline: chrono::DateTime<chrono::Utc>,
    generation: &'a str,
}

async fn insert_forged_plugin_effect_with_arguments(
    access: &ConfigAccess,
    spec: ForgedEffectSpec<'_>,
) -> String {
    let internal_id = gents_session::session::plugin_effect_rows::PluginEffectBinding::internal_id(
        spec.parent_doc,
        spec.ordinal,
    );
    let requester_field = spec
        .requester_did
        .map(|did| format!(r#"requester_did: "{}", "#, escape_graphql_string(did)))
        .unwrap_or_default();
    let started_field = if spec.lifecycle_state == "running" {
        format!(
            r#"started_at: "{}", "#,
            escape_graphql_string(&chrono::Utc::now().to_rfc3339())
        )
    } else {
        String::new()
    };
    let created = access
        .write(
            "test.forged_accounting_plugin_effect",
            &gents_store::test_support::filed_rows_as(
                access,
                &format!(
                    r#"mutation {{ create_AgentToolCall(input: {{
                        tool_call_key: "{}", tool_call_id: "{}", tool_name: "{}",
                        request_doc_id: "{}", session_id: "{}", node_did: "{}", {requester_field}
                        message_sequence: {}, status: "{}", lifecycle_state: "{}", {started_field}
                        plugin_parent_tool_call_doc_id: "{}", plugin_effect_ordinal: {},
                        await_mode: "foreground", deadline_at: "{}"
                    }}) {{ _docID }} }}"#,
                    escape_graphql_string(&internal_id),
                    escape_graphql_string(&internal_id),
                    escape_graphql_string(spec.tool_name),
                    escape_graphql_string(spec.request_doc),
                    escape_graphql_string(spec.session_id),
                    escape_graphql_string(spec.node_did),
                    spec.message_sequence,
                    escape_graphql_string(spec.lifecycle_state),
                    escape_graphql_string(spec.lifecycle_state),
                    escape_graphql_string(spec.parent_doc),
                    spec.ordinal,
                    escape_graphql_string(&spec.deadline.to_rfc3339()),
                ),
            )
            .await,
        )
        .await
        .unwrap();
    let child_doc = gents_store::graphql::created_doc_id(&created, "AgentToolCall").unwrap();
    let segment = gents_protocol::output::OutputSegment {
        node_did: spec.node_did.to_owned(),
        requester_did: spec.requester_did.map(str::to_owned),
        session_id: spec.session_id.to_owned(),
        request_doc_id: spec.request_doc.to_owned(),
        source: gents_protocol::output::OutputSource::ToolEffectArguments {
            tool_call_doc_id: child_doc.clone(),
        },
        writer: gents_protocol::output::OutputWriter::RequestExecution {
            execution_generation: spec.generation.to_owned(),
        },
        ordinal: Some(0),
        runs: vec![gents_protocol::output::SegmentRun {
            stream: 0,
            bytes: u32::try_from(spec.arguments.len()).unwrap(),
            declaration: Some(gents_protocol::output::StreamDeclaration {
                block_index: 0,
                part_index: 0,
                payload: gents_protocol::output::StreamPayload::ToolArguments {
                    id: internal_id,
                    call_id: None,
                    name: spec.tool_name.to_owned(),
                },
            }),
        }],
        stream_bytes_after: Some(vec![spec.arguments.len() as u64]),
        close: Some(gents_protocol::output::SourceClose::Closed {
            outcome: gents_protocol::output::OutputOutcome::Complete,
            segments: 1,
            stream_bytes: vec![spec.arguments.len() as u64],
        }),
        payload: spec.arguments.to_owned(),
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    access
        .transact_write("test.forged_accounting_plugin_effect_args", |txn| {
            let segment = segment.clone();
            Box::pin(async move {
                let (variables, _, _) =
                    gents_store::config_client::session_children::output_segment_inline_bound_variables(
                        txn, &segment,
                    )
                    .await?;
                txn.execute_with_variables(
                    gents_protocol::output::rows::CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                    &variables,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    child_doc
}

#[nuclei::test]
async fn nested_plugin_effect_accounting_enforces_bounds_on_normal_and_preserves_exceptional() {
    let (fixture, request_owner) =
        gents_toolcalls::call::lifecycle::admission_fixture::published_admission_with_owner(
            gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmissionOptions {
                name: "account-nested-bounds".to_owned(),
                composition: gents_observe::lifecycle_hooks::composition(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmission {
        node,
        path,
        tool: root,
        ..
    } = fixture;
    let generation = root.execution_generation().unwrap().to_owned();
    let request_doc = root.request_doc_id().unwrap().to_owned();
    let session = root.session_id().to_owned();
    let node_did = root.node_did().to_owned();
    let requester = root.requester_did().map(str::to_owned);
    let message_sequence = root.message_sequence;
    let deadline = root.deadline_at;

    let mut chain = vec![root];
    for depth in 1..=gents_protocol::plugin_tool_call_limits::MAX_COMPOSITION_DEPTH {
        let mut child = chain
            .last()
            .unwrap()
            .admit_plugin_effect(1, "nested_tool", &format!(r#"{{"depth":{depth}}}"#))
            .await
            .unwrap();
        child.start_running().await.unwrap();
        chain.push(child);
    }
    let mut sibling_branch = chain[1]
        .admit_plugin_effect(2, "nested_tool", r#"{"branch":"sibling"}"#)
        .await
        .unwrap();
    sibling_branch.start_running().await.unwrap();
    sibling_branch.complete("sibling done").await.unwrap();
    let cap_doc = chain.last().unwrap().doc_id().unwrap().to_owned();
    for call in chain.iter_mut().skip(1).rev() {
        call.complete("nested done").await.unwrap();
    }
    chain[0].complete("root done").await.unwrap();

    let access = ConfigAccess::local_with_optional_agent_signer(
        node.clone(),
        request_owner.actor_did().unwrap(),
        request_owner.managed_agent_signer(),
    )
    .unwrap();
    account_request_tools(&access, &request_doc, &session, &generation, true)
        .await
        .expect("depths 1..=MAX_COMPOSITION_DEPTH and shared-prefix siblings must account cleanly");

    let over_cap_pending_doc = insert_forged_plugin_effect_with_arguments(
        &access,
        ForgedEffectSpec {
            parent_doc: &cap_doc,
            ordinal: 1,
            tool_name: "nested_tool",
            arguments: r#"{"depth":"over-cap"}"#,
            lifecycle_state: "pending",
            request_doc: &request_doc,
            session_id: &session,
            node_did: &node_did,
            requester_did: requester.as_deref(),
            message_sequence,
            deadline,
            generation: &generation,
        },
    )
    .await;
    let over_cap_running_doc = insert_forged_plugin_effect_with_arguments(
        &access,
        ForgedEffectSpec {
            parent_doc: &cap_doc,
            ordinal: 2,
            tool_name: "nested_tool",
            arguments: r#"{"depth":"over-cap-running"}"#,
            lifecycle_state: "running",
            request_doc: &request_doc,
            session_id: &session,
            node_did: &node_did,
            requester_did: requester.as_deref(),
            message_sequence,
            deadline,
            generation: &generation,
        },
    )
    .await;

    let normal_err = account_request_tools(&access, &request_doc, &session, &generation, true)
        .await
        .expect_err("normal completion must reject depth exceeding MAX_COMPOSITION_DEPTH");
    assert!(
        format!("{normal_err:#}").contains("plugin effect lacks exact accepted provenance"),
        "{normal_err:#}"
    );

    account_request_tools(&access, &request_doc, &session, &generation, false)
        .await
        .expect("exceptional accounting must still settle over-cap rows");
    let settled = access
        .execute(&format!(
            r#"{{ pending: AgentToolCall(docID: "{}") {{ lifecycle_state }} running: AgentToolCall(docID: "{}") {{ lifecycle_state stuck_since }} }}"#,
            escape_graphql_string(&over_cap_pending_doc),
            escape_graphql_string(&over_cap_running_doc),
        ))
        .await
        .unwrap();
    assert_eq!(
        settled["data"]["pending"][0]["lifecycle_state"],
        "cancelled"
    );
    assert_eq!(settled["data"]["running"][0]["lifecycle_state"], "running");
    assert!(!settled["data"]["running"][0]["stuck_since"].is_null());

    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(path);

    let (fixture, request_owner) =
        gents_toolcalls::call::lifecycle::admission_fixture::published_admission_with_owner(
            gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmissionOptions {
                name: "account-spawned-child-bounds".to_owned(),
                composition: gents_observe::lifecycle_hooks::composition(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmission {
        node,
        path,
        tool: mut root,
        ..
    } = fixture;
    let generation = root.execution_generation().unwrap().to_owned();
    let request_doc = root.request_doc_id().unwrap().to_owned();
    let session = root.session_id().to_owned();
    let node_did = root.node_did().to_owned();
    let requester = root.requester_did().map(str::to_owned);
    let message_sequence = root.message_sequence;
    let deadline = root.deadline_at;

    let spawn_args = serde_json::json!({
        "argv": ["spawn", "script"],
        "options": {"arguments": {"script": "child"}}
    })
    .to_string();
    let mut plugin_spawn = root
        .admit_plugin_effect(
            1,
            gents_protocol::tool_names::PROCESS_TOOL_NAME,
            &spawn_args,
        )
        .await
        .unwrap();
    plugin_spawn.start_running().await.unwrap();
    let mut spawned = plugin_spawn
        .admit_spawned_background(
            gents_toolcalls::call::lifecycle::SpawnedBackgroundToolAdmission {
                tool_name: "script".to_string(),
                deadline_at: deadline,
                selected_tool_identity: None,
            },
            "spawned background receipt",
        )
        .await
        .unwrap();
    spawned.start_running().await.unwrap();
    spawned.complete("spawned done").await.unwrap();
    root.complete("root done").await.unwrap();
    let spawned_doc = spawned.doc_id().unwrap().to_owned();

    let access = ConfigAccess::local_with_optional_agent_signer(
        node.clone(),
        request_owner.actor_did().unwrap(),
        request_owner.managed_agent_signer(),
    )
    .unwrap();
    let forged_under_spawned = insert_forged_plugin_effect_with_arguments(
        &access,
        ForgedEffectSpec {
            parent_doc: &spawned_doc,
            ordinal: 1,
            tool_name: "nested_tool",
            arguments: r#"{"under":"plugin-spawned"}"#,
            lifecycle_state: "pending",
            request_doc: &request_doc,
            session_id: &session,
            node_did: &node_did,
            requester_did: requester.as_deref(),
            message_sequence,
            deadline,
            generation: &generation,
        },
    )
    .await;

    let normal_err = account_request_tools(&access, &request_doc, &session, &generation, true)
        .await
        .expect_err("normal completion must reject plugin effect under plugin-spawned background");
    assert!(
        format!("{normal_err:#}").contains("plugin effect lacks exact accepted provenance"),
        "{normal_err:#}"
    );

    account_request_tools(&access, &request_doc, &session, &generation, false)
        .await
        .expect("exceptional accounting must still cancel pending effect under plugin-spawned background");
    let settled = access
        .execute(&format!(
            r#"{{ AgentToolCall(docID: "{}") {{ lifecycle_state }} }}"#,
            escape_graphql_string(&forged_under_spawned),
        ))
        .await
        .unwrap();
    assert_eq!(
        settled["data"]["AgentToolCall"][0]["lifecycle_state"],
        "cancelled"
    );

    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(path);
}
