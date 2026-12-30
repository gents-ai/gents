use gents_protocol::output::{MessagePublication, PresentedPayload};
use gents_protocol::tool_call::ToolCallState;
use gents_session::tool_call::query::result::*;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

#[nuclei::test]
async fn plugin_child_reads_canonical_sources_after_parent_terminal_without_transcript() {
    let (fixture, request_owner) =
        gents_toolcalls::call::lifecycle::admission_fixture::published_admission_with_owner(
            gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmissionOptions {
                name: "plugin-child-reader".to_owned(),
                composition: gents_session::test_support::no_lifecycle_plugins(),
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
    let arguments = r#"{"value":"input"}"#;
    let mut child = parent
        .admit_plugin_effect(1, "fixture_effect", arguments)
        .await
        .unwrap();
    let child_doc = child.doc_id().unwrap().to_owned();
    let node_did = parent.node_did().to_owned();
    let session_id = parent.session_id().to_owned();
    let requester = parent.requester_did().map(str::to_owned);
    let access = ConfigAccess::local_as(node.clone(), child.actor().clone());
    assert_eq!(
        load_tool_call_arguments(
            &access,
            &child_doc,
            &node_did,
            &session_id,
            requester.as_deref()
        )
        .await
        .unwrap(),
        arguments
    );
    child.start_running().await.unwrap();
    let mut replay = gents_toolcalls::call::lifecycle::ToolCallLifecycle::load_by_doc_id_as(
        node.clone(),
        child.actor().clone(),
        &child_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .unwrap()
    .unwrap();
    replay.inherit_signer(&child).unwrap();
    child
        .complete_raw_with_presentation(
            "effect result",
            "[bounded effect]",
            gents_protocol::output::PayloadPresentation::Composed {
                parts: vec![gents_protocol::output::PresentationPart::Literal {
                    text: "[bounded effect]".into(),
                }],
            },
        )
        .await
        .unwrap();
    assert!(!replay
        .complete_raw_with_presentation(
            "effect result",
            "[bounded effect]",
            gents_protocol::output::PayloadPresentation::Composed {
                parts: vec![gents_protocol::output::PresentationPart::Literal {
                    text: "[bounded effect]".into()
                }]
            },
        )
        .await
        .unwrap());
    replay.set_state(ToolCallState::Running);
    assert!(replay
        .complete_raw_with_presentation(
            "effect result",
            "[changed presentation]",
            gents_protocol::output::PayloadPresentation::Composed {
                parts: vec![gents_protocol::output::PresentationPart::Literal {
                    text: "[changed presentation]".into()
                }]
            },
        )
        .await
        .is_err());
    parent.complete("parent result").await.unwrap();
    let presentation = load_tool_call_presentation(
        &access,
        &child_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(presentation.arguments, arguments);
    assert_eq!(presentation.result.as_deref(), Some("[bounded effect]"));
    let read = child
        .access()
        .unwrap()
        .transact_write("test.plugin_child_read", |txn| {
            Box::pin(load_tool_call_read_in_txn(
                txn,
                &child_doc,
                &node_did,
                &session_id,
                requester.as_deref(),
            ))
        })
        .await
        .unwrap();
    assert_eq!(read.raw_result.as_deref(), Some("effect result"));
    assert_eq!(
        render_tool_result(read.result.as_ref().unwrap()).unwrap(),
        "[bounded effect]"
    );
    let headers = scoped_canonical_headers(
        ReadSource::Access(&access),
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .unwrap();
    assert!(headers.iter().all(|row| !matches!(&row.message.publication,
            MessagePublication::ToolDelivery { tool_call_doc_id } if tool_call_doc_id == &child_doc)));
    let foreign = PresentedPayload {
        output: child.arguments.clone().unwrap(),
        presentation: gents_protocol::output::PayloadPresentation::Full,
    };
    child.access().unwrap().transact_write("test.forged_child_output_reference", |txn| {
            let foreign = foreign.clone();
            let doc = escape_graphql_string(&child_doc);
            Box::pin(async move {
                txn.execute_with_variables(&format!(
                    r#"mutation($output: JSON) {{ update_AgentToolCall(docID: "{doc}", input: {{ terminal_output: $output }}) {{ _docID }} }}"#
                ), &serde_json::json!({"output": foreign})).await?;
                Ok::<_, anyhow::Error>(())
            })
        }).await.unwrap();
    assert!(load_tool_call_result(
        &access,
        &child_doc,
        &node_did,
        &session_id,
        requester.as_deref()
    )
    .await
    .is_err());
    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(path);
}

#[nuclei::test]
async fn plugin_child_timeout_preserves_diagnostic_presentation_and_raw_output() {
    let (fixture, request_owner) =
        gents_toolcalls::call::lifecycle::admission_fixture::published_admission_with_owner(
            gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmissionOptions {
                name: "plugin-child-timeout-reader".to_owned(),
                composition: gents_session::test_support::no_lifecycle_plugins(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmission {
        node,
        path,
        tool: parent,
        ..
    } = fixture;
    let mut child = parent
        .admit_plugin_effect(1, "fixture_effect", "{}")
        .await
        .unwrap();
    child.start_running().await.unwrap();
    let binding = child.tool_output_binding().unwrap();
    gents_toolcalls::call::lifecycle::delivery::append_tool_output(&binding, "partial output")
        .await
        .unwrap();
    child.timeout().await.unwrap();
    let child_doc = child.doc_id().unwrap().to_owned();
    let node_did = child.node_did().to_owned();
    let session_id = child.session_id().to_owned();
    let requester = child.requester_did().map(str::to_owned);
    let read = child
        .access()
        .unwrap()
        .transact_write("test.plugin_child_timeout", |txn| {
            Box::pin(load_tool_call_read_in_txn(
                txn,
                &child_doc,
                &node_did,
                &session_id,
                requester.as_deref(),
            ))
        })
        .await
        .unwrap();
    assert_eq!(read.raw_result.as_deref(), Some("partial output"));
    let presented = render_tool_result(read.result.as_ref().unwrap()).unwrap();
    assert!(presented.contains("partial output"));
    assert!(presented.contains("tool call deadline exceeded"));
    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(path);
}

#[nuclei::test]
async fn plugin_child_reader_rejects_foreign_stable_identity_before_loading_arguments() {
    let (fixture, request_owner) =
        gents_toolcalls::call::lifecycle::admission_fixture::published_admission_with_owner(
            gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmissionOptions {
                name: "plugin-child-identity-reader".to_owned(),
                composition: gents_session::test_support::no_lifecycle_plugins(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmission {
        node,
        path,
        tool: parent,
        ..
    } = fixture;
    let parent_doc = escape_graphql_string(parent.doc_id().unwrap());
    let request_doc = escape_graphql_string(parent.request_doc_id().unwrap());
    let session_id = parent.session_id().to_owned();
    let node_did = parent.node_did().to_owned();
    let access = parent.access().unwrap();
    let created = access.write("test.forged_plugin_child", &gents_store::test_support::filed_rows_as(&access, &format!(
            r#"mutation {{ create_AgentToolCall(input: {{
                tool_call_key: "forged-effect", tool_call_id: "forged-effect", tool_name: "fixture_effect",
                request_doc_id: "{request_doc}", session_id: "{}", node_did: "{}",
                message_sequence: {}, lifecycle_state: "pending", plugin_parent_tool_call_doc_id: "{parent_doc}",
                plugin_effect_ordinal: 1, await_mode: "foreground", deadline_at: "{}"
            }}) {{ _docID }} }}"#,
            escape_graphql_string(&session_id), escape_graphql_string(&node_did), parent.message_sequence,
            escape_graphql_string(&parent.deadline_at.to_rfc3339()),
        )).await).await.unwrap();
    let doc_id = gents_store::graphql::created_doc_id(&created, "AgentToolCall").unwrap();
    let error = load_tool_call_arguments(&access, &doc_id, &node_did, &session_id, None)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("invalid plugin effect provenance"),
        "{error:#}"
    );
    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(path);
}

#[nuclei::test]
async fn background_plugin_child_remains_readable_after_completion_notification() {
    let (fixture, request_owner) =
        gents_toolcalls::call::lifecycle::admission_fixture::published_admission_with_owner(
            gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmissionOptions {
                name: "bg-plugin-child-reader".to_owned(),
                composition: gents_session::test_support::no_lifecycle_plugins(),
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
    let arguments = r#"{"workflow":"calibration-review"}"#;
    let mut child = parent
        .admit_background_plugin_effect(1, "workflow", arguments)
        .await
        .unwrap();
    let mut forged_child = parent
        .admit_background_plugin_effect(2, "workflow", arguments)
        .await
        .unwrap();
    let mut settled_child = parent
        .admit_background_plugin_effect(3, "workflow", arguments)
        .await
        .unwrap();
    let child_doc = child.doc_id().unwrap().to_owned();
    let forged_doc = forged_child.doc_id().unwrap().to_owned();
    let settled_doc = settled_child.doc_id().unwrap().to_owned();
    let node_did = parent.node_did().to_owned();
    let session_id = parent.session_id().to_owned();
    let requester = parent.requester_did().map(str::to_owned);
    let access = ConfigAccess::local_as(node.clone(), child.actor().clone());

    child.start_running().await.unwrap();
    assert!(child
        .publish_background_receipt("accepted background workflow")
        .await
        .unwrap());
    forged_child.start_running().await.unwrap();
    assert!(forged_child
        .publish_background_receipt("accepted forged workflow")
        .await
        .unwrap());
    settled_child.start_running().await.unwrap();
    assert!(settled_child
        .publish_background_receipt("accepted settled workflow")
        .await
        .unwrap());
    parent.complete("script returned handle").await.unwrap();
    child
        .complete("full calibration workflow output")
        .await
        .unwrap();

    let parent_request_id = child.calling_request_id().await.unwrap();
    gents_toolcalls::background::completion::append_background_tool_completion(
        &node,
        &child.access().unwrap(),
        &gents_toolcalls::background::completion::BackgroundToolCompletion {
            parent_session_id: &session_id,
            parent_request_id: &parent_request_id,
            tool_call_doc_id: &child_doc,
            tool_name: "workflow",
            status: "completed",
            result: "full calibration workflow output",
            reason: None,
            wake: gents_protocol::request_lifecycle::RequestHopCause::Continuation,
        },
    )
    .await
    .unwrap();

    let headers = scoped_canonical_headers(
        ReadSource::Access(&access),
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(
        headers
            .iter()
            .filter(|row| matches!(
                &row.message.publication,
                MessagePublication::ToolDelivery { tool_call_doc_id } if tool_call_doc_id == &child_doc
            ))
            .count(),
        1,
        "background plugin effect publishes one completion notification"
    );

    let read = child
        .access()
        .unwrap()
        .transact_write("test.bg_plugin_child_read", |txn| {
            Box::pin(load_tool_call_read_in_txn(
                txn,
                &child_doc,
                &node_did,
                &session_id,
                requester.as_deref(),
            ))
        })
        .await
        .unwrap();
    assert_eq!(read.arguments, arguments);
    assert_eq!(
        read.raw_result.as_deref(),
        Some("full calibration workflow output")
    );
    assert_eq!(
        render_tool_result(read.result.as_ref().unwrap()).unwrap(),
        "full calibration workflow output"
    );

    let presentation = load_tool_call_presentation(
        &access,
        &child_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(presentation.arguments, arguments);
    assert_eq!(
        presentation.result.as_deref(),
        Some("full calibration workflow output")
    );

    let notification_header = headers
        .iter()
        .find(|row| {
            matches!(
                &row.message.publication,
                MessagePublication::ToolDelivery { tool_call_doc_id } if tool_call_doc_id == &child_doc
            )
        })
        .unwrap()
        .clone();

    forged_child
        .complete("full calibration workflow output")
        .await
        .unwrap();
    let forged_close_doc_id = {
        let row = access
            .execute(&format!(
                r#"{{ AgentToolCall(docID: "{}") {{ terminal_output }} }}"#,
                escape_graphql_string(&forged_doc)
            ))
            .await
            .unwrap();
        let payload: PresentedPayload =
            serde_json::from_value(row["data"]["AgentToolCall"][0]["terminal_output"].clone())
                .unwrap();
        payload.output.close_doc_id
    };
    let (_, forged_parts) = gents_protocol::rendering::tool_completion_presentation(
        &format!("plugin-effect:{}:2", parent.doc_id().unwrap()),
        "workflow",
        "completed",
        "full calibration workflow output",
        None,
        gents_protocol::rendering::NOTIFICATION_SUMMARY_BYTES,
    );
    let mut forged_message = notification_header.message.clone();
    forged_message.message_key =
        gents_protocol::background_completion::background_completion_notification_message_key(
            &forged_doc,
            "tool",
        );
    forged_message.request_doc_id = Some("bae-nonexistent-wake-request".into());
    forged_message.sequence += 1;
    forged_message.publication = MessagePublication::ToolDelivery {
        tool_call_doc_id: forged_doc.clone(),
    };
    forged_message.blocks = vec![gents_protocol::output::MessageBlock::Text {
        text: PresentedPayload {
            output: gents_protocol::output::PayloadRef {
                close_doc_id: forged_close_doc_id,
                stream: 0,
            },
            presentation: gents_protocol::output::PayloadPresentation::Composed {
                parts: forged_parts,
            },
        },
    }];
    child
        .access()
        .unwrap()
        .transact_write("test.bg_plugin_forged_wake_request", |txn| {
            let forged_message = forged_message.clone();
            Box::pin(async move {
                let (vars, session_doc_id, inline_linked) =
                    gents_store::config_client::session_children::transcript_message_inline_bound_variables(
                        txn,
                        &forged_message,
                    )
                    .await?;
                let created = txn
                    .execute_with_variables(
                        gents_protocol::output::rows::CREATE_AGENT_MESSAGE_MUTATION,
                        &vars,
                    )
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "AgentMessage")?;
                gents_store::config_client::session_children::stage_inline_session_child_in_txn(
                    txn,
                    gents_store::config_client::session_children::SessionChildCollection::AgentMessage,
                    &doc_id,
                    &session_doc_id,
                    inline_linked,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    let forged_err = load_tool_call_presentation(
        &access,
        &forged_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{forged_err:#}").contains("unknown request"),
        "{forged_err:#}"
    );

    settled_child
        .complete("settled without wake workflow output")
        .await
        .unwrap();
    let parent_request_doc_id = parent.request_doc_id().unwrap().to_owned();
    child
        .access()
        .unwrap()
        .write(
            "test.bg_plugin_fail_parent_for_settled_without_wake",
            &format!(
                r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "failed" }}) {{ _docID }} }}"#,
                escape_graphql_string(&parent_request_doc_id),
            ),
        )
        .await
        .unwrap();
    gents_toolcalls::background::completion::append_background_tool_completion(
        &node,
        &settled_child.access().unwrap(),
        &gents_toolcalls::background::completion::BackgroundToolCompletion {
            parent_session_id: &session_id,
            parent_request_id: &parent_request_id,
            tool_call_doc_id: &settled_doc,
            tool_name: "workflow",
            status: "completed",
            result: "settled without wake workflow output",
            reason: None,
            wake: gents_protocol::request_lifecycle::RequestHopCause::Continuation,
        },
    )
    .await
    .unwrap();
    let settled_headers = scoped_canonical_headers(
        ReadSource::Access(&access),
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .unwrap();
    let settled_notice = settled_headers
        .iter()
        .find(|row| {
            matches!(
                &row.message.publication,
                MessagePublication::ToolDelivery { tool_call_doc_id } if tool_call_doc_id == &settled_doc
            )
        })
        .unwrap();
    assert_eq!(
        settled_notice.message.request_doc_id.as_deref(),
        Some(parent_request_doc_id.as_str())
    );
    let settled_presentation = load_tool_call_presentation(
        &access,
        &settled_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .unwrap();
    assert_eq!(
        settled_presentation.result.as_deref(),
        Some("settled without wake workflow output")
    );

    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(path);
}

struct ForgedEffectRow<'a> {
    parent_doc: &'a str,
    request_doc: &'a str,
    session_id: &'a str,
    node_did: &'a str,
    requester: Option<&'a str>,
    sequence: u32,
    deadline: chrono::DateTime<chrono::Utc>,
}

async fn create_forged_plugin_effect(
    access: &ConfigAccess,
    label: &'static str,
    row: ForgedEffectRow<'_>,
) -> String {
    let effect_id = gents_session::session::plugin_effect_rows::PluginEffectBinding::internal_id(
        row.parent_doc,
        1,
    );
    let requester_field = row
        .requester
        .map(|did| format!(r#"requester_did: "{}", "#, escape_graphql_string(did)))
        .unwrap_or_default();
    let created = access
        .write(
            label,
            &gents_store::test_support::filed_rows_as(
                access,
                &format!(
                    r#"mutation {{ create_AgentToolCall(input: {{
                        tool_call_key: "{}", tool_call_id: "{}", tool_name: "nested_tool",
                        request_doc_id: "{}", session_id: "{}", node_did: "{}", {requester_field}
                        message_sequence: {}, lifecycle_state: "completed",
                        plugin_parent_tool_call_doc_id: "{}", plugin_effect_ordinal: 1,
                        await_mode: "foreground", deadline_at: "{}"
                    }}) {{ _docID }} }}"#,
                    escape_graphql_string(&effect_id),
                    escape_graphql_string(&effect_id),
                    escape_graphql_string(row.request_doc),
                    escape_graphql_string(row.session_id),
                    escape_graphql_string(row.node_did),
                    row.sequence,
                    escape_graphql_string(row.parent_doc),
                    escape_graphql_string(&row.deadline.to_rfc3339()),
                ),
            )
            .await,
        )
        .await
        .unwrap();
    gents_store::graphql::created_doc_id(&created, "AgentToolCall").unwrap()
}

#[nuclei::test]
async fn nested_plugin_effect_result_enforces_depth_cap_and_spawned_child_boundary() {
    let (fixture, request_owner) =
        gents_toolcalls::call::lifecycle::admission_fixture::published_admission_with_owner(
            gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmissionOptions {
                name: "nested-plugin-result-bounds".to_owned(),
                composition: gents_session::test_support::no_lifecycle_plugins(),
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
    let node_did = root.node_did().to_owned();
    let session_id = root.session_id().to_owned();
    let requester = root.requester_did().map(str::to_owned);
    let access = root.access().unwrap();

    let mut chain = vec![root];
    for depth in 1..=gents_protocol::plugin_tool_call_limits::MAX_COMPOSITION_DEPTH {
        let args = format!(r#"{{"depth":{depth}}}"#);
        let mut child = chain
            .last()
            .unwrap()
            .admit_plugin_effect(1, "nested_tool", &args)
            .await
            .unwrap();
        child.start_running().await.unwrap();
        chain.push(child);
    }

    let cap_doc = chain.last().unwrap().doc_id().unwrap().to_owned();
    let cap_request_doc = chain.last().unwrap().request_doc_id().unwrap().to_owned();
    let cap_sequence = chain.last().unwrap().message_sequence;
    let cap_deadline = chain.last().unwrap().deadline_at;

    for depth in (1..=gents_protocol::plugin_tool_call_limits::MAX_COMPOSITION_DEPTH as usize).rev()
    {
        chain[depth]
            .complete(&format!("result-depth-{depth}"))
            .await
            .unwrap();
    }

    for (depth, call) in chain.iter().enumerate().skip(1) {
        let doc_id = call.doc_id().unwrap();
        let args = load_tool_call_arguments(
            &access,
            doc_id,
            &node_did,
            &session_id,
            requester.as_deref(),
        )
        .await
        .unwrap();
        assert_eq!(args, format!(r#"{{"depth":{depth}}}"#));
        let result = load_tool_call_result(
            &access,
            doc_id,
            &node_did,
            &session_id,
            requester.as_deref(),
        )
        .await
        .unwrap();
        assert_eq!(
            render_tool_result(&result).unwrap(),
            format!("result-depth-{depth}")
        );
    }

    let over_cap_doc = create_forged_plugin_effect(
        &access,
        "test.forged_over_cap_query_result",
        ForgedEffectRow {
            parent_doc: &cap_doc,
            request_doc: &cap_request_doc,
            session_id: &session_id,
            node_did: &node_did,
            requester: requester.as_deref(),
            sequence: cap_sequence,
            deadline: cap_deadline,
        },
    )
    .await;
    let over_cap_err = load_tool_call_result(
        &access,
        &over_cap_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .expect_err("depth exceeding MAX_COMPOSITION_DEPTH must fail closed");
    assert!(
        format!("{over_cap_err:#}").contains("plugin effect lacks exact accepted provenance"),
        "{over_cap_err:#}"
    );

    let mut pending_parent = chain[0]
        .admit_plugin_effect(3, "nested_tool", r#"{"pending":true}"#)
        .await
        .unwrap();
    let pending_parent_doc = pending_parent.doc_id().unwrap().to_owned();
    let under_pending_doc = create_forged_plugin_effect(
        &access,
        "test.forged_effect_under_pending_parent",
        ForgedEffectRow {
            parent_doc: &pending_parent_doc,
            request_doc: &cap_request_doc,
            session_id: &session_id,
            node_did: &node_did,
            requester: requester.as_deref(),
            sequence: cap_sequence,
            deadline: cap_deadline,
        },
    )
    .await;
    let pending_err = load_tool_call_result(
        &access,
        &under_pending_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .expect_err("plugin effect under a pending parent must fail closed");
    assert!(
        format!("{pending_err:#}").contains("plugin effect lacks exact accepted provenance"),
        "{pending_err:#}"
    );

    pending_parent
        .cancel_before_dispatch(gents_protocol::tool_call::CancelCause::Interrupted)
        .await
        .unwrap();
    let cancelled_err = load_tool_call_result(
        &access,
        &under_pending_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .expect_err("plugin effect under a cancelled-before-dispatch parent must fail closed");
    assert!(
        format!("{cancelled_err:#}").contains("plugin effect lacks exact accepted provenance"),
        "{cancelled_err:#}"
    );

    access
        .write(
            "test.corrupt_parent_unknown_lifecycle_state",
            &format!(
                r#"mutation {{ update_AgentToolCall(docID: "{}", input: {{ lifecycle_state: "unrecognized", started_at: "{}" }}) {{ _docID }} }}"#,
                escape_graphql_string(&pending_parent_doc),
                escape_graphql_string(&chrono::Utc::now().to_rfc3339()),
            ),
        )
        .await
        .unwrap();
    let unknown_state_err = load_tool_call_result(
        &access,
        &under_pending_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .expect_err("plugin effect under an unrecognized parent lifecycle state must fail closed");
    assert!(
        format!("{unknown_state_err:#}").contains("plugin effect lacks exact accepted provenance"),
        "{unknown_state_err:#}"
    );

    let spawn_args = serde_json::json!({
        "argv": ["spawn", "script"],
        "options": {"arguments": {"script": "child"}}
    })
    .to_string();
    let mut plugin_spawn = chain[0]
        .admit_plugin_effect(
            2,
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
                deadline_at: cap_deadline,
                selected_tool_identity: None,
            },
            "spawned background receipt",
        )
        .await
        .unwrap();
    spawned.start_running().await.unwrap();
    let spawned_doc = spawned.doc_id().unwrap().to_owned();
    let forged_spawned_doc = create_forged_plugin_effect(
        &access,
        "test.forged_effect_under_plugin_spawned_query_result",
        ForgedEffectRow {
            parent_doc: &spawned_doc,
            request_doc: &cap_request_doc,
            session_id: &session_id,
            node_did: &node_did,
            requester: requester.as_deref(),
            sequence: cap_sequence,
            deadline: cap_deadline,
        },
    )
    .await;
    let spawned_err = load_tool_call_result(
        &access,
        &forged_spawned_doc,
        &node_did,
        &session_id,
        requester.as_deref(),
    )
    .await
    .expect_err("plugin effect under a plugin-spawned background call must fail closed");
    assert!(
        format!("{spawned_err:#}").contains("plugin effect lacks exact accepted provenance"),
        "{spawned_err:#}"
    );

    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(path);
}
