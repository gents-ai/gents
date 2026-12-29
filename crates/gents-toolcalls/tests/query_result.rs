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
    let child_doc = child.doc_id().unwrap().to_owned();
    let node_did = parent.node_did().to_owned();
    let session_id = parent.session_id().to_owned();
    let requester = parent.requester_did().map(str::to_owned);
    let access = ConfigAccess::local_as(node.clone(), child.actor().clone());

    child.start_running().await.unwrap();
    assert!(child
        .publish_background_receipt("accepted background workflow")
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

    drop(request_owner);
    node.shutdown().await.expect("shut down test node");
    let _ = std::fs::remove_dir_all(path);
}
