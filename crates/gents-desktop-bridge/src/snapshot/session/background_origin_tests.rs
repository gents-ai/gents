use super::*;
use crate::snapshot::tests::push_canonical_text_message;
use gents_observe::client_projection::query::TranscriptWindow;
use gents_observe::client_projection::store::ClientStoreRows;
use gents_protocol::output::rows::{
    output_segment_create_variables, transcript_message_create_variables,
    CREATE_AGENT_MESSAGE_MUTATION, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
};
use gents_protocol::output::{MessageBlock, MessageRole};

#[nuclei::test]
async fn persisted_background_inputs_keep_origin_across_transcript_windows() {
    let home = gents_session::test_support::AgentHome::start_with(
        "background-origin",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = home.node.clone();
    let amy = home.node_identity.did().to_owned();
    let agent = home.agent_did();
    let access = home.user_access.clone();
    home.agent_access.write(
        "test.background_origin", &gents_store::test_support::filed_rows_as(&home.agent_access, &format!(
            r#"mutation {{ create_AgentSession(input: {{node_did:"{amy}", agent_did:"{agent}", session_id:"origin", created_at:"2026-10-26T00:00:00Z"}}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();
    let mut requests = Vec::new();
    for (id, input) in [
        (
            "wake",
            r#"{queue:{source:"background_completion",policy:"coalesce",key:"background_completion:origin",background_completion_wake_version:1}}"#,
        ),
        ("person", "null"),
    ] {
        let query = format!(
            r#"mutation {{ create_AgentRequest(input: {{purpose:"normal", node_did:"{amy}", agent_did:"{agent}", request_id:"{id}", session_id:"origin", lifecycle_state:"completed", input:{input}, created_at:"2026-10-26T00:00:00Z"}}) {{ _docID }} }}"#
        );
        let response = home
            .agent_access
            .write(
                "test.background_origin",
                &gents_store::test_support::filed_rows_as(&home.agent_access, &query).await,
            )
            .await
            .unwrap();
        requests.push(gents_store::graphql::created_doc_id(&response, "AgentRequest").unwrap());
    }
    let wake = gents_protocol::background_completion::BACKGROUND_COMPLETION_WAKE_PROMPT;
    let success = "<tool-completion tool_call_id=\"spawned:one\" status=\"completed\"><result>done</result></tool-completion>";
    let failure = "<tool-completion tool_call_id=\"spawned:two\" status=\"failed\"><result>failed</result></tool-completion>";
    let messages = [
        (
            "background-completion-notification:tool-one:tool".to_owned(),
            &requests[0],
            success,
        ),
        (
            "background-completion-notification:tool-two:tool".to_owned(),
            &requests[0],
            failure,
        ),
        (
            format!("authored:{}:prompt", requests[0]),
            &requests[0],
            wake,
        ),
        (
            format!("authored:{}:prompt", requests[1]),
            &requests[1],
            wake,
        ),
    ];
    for (index, (key, request, content)) in messages.iter().enumerate() {
        let mut rows = ClientStoreRows::default();
        push_canonical_text_message(
            &mut rows,
            key,
            "origin",
            Some(request),
            (index + 1) as u32,
            MessageRole::User,
            content,
        );
        let mut header = rows.transcript_messages.pop().unwrap().message;
        let mut segment = rows.output_segments.pop().unwrap().segment;
        header.node_did.clone_from(&amy);
        segment.node_did.clone_from(&amy);
        home.agent_access
            .transact_write("test.background_origin_output", |txn| {
                let mut header = header.clone();
                let segment = segment.clone();
                Box::pin(async move {
                    let response = txn
                        .execute_with_variables(
                            CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                            &gents_store::test_support::filed_variables_in_txn(
                                txn,
                                "AgentOutputSegment",
                                output_segment_create_variables(&segment)?,
                            )
                            .await,
                        )
                        .await?;
                    let close =
                        gents_store::graphql::created_doc_id(&response, "AgentOutputSegment")?;
                    if let MessageBlock::Text { text } = &mut header.blocks[0] {
                        text.output.close_doc_id = close;
                    }
                    txn.execute_with_variables(
                        CREATE_AGENT_MESSAGE_MUTATION,
                        &gents_store::test_support::filed_variables_in_txn(
                            txn,
                            "AgentMessage",
                            transcript_message_create_variables(&header)?,
                        )
                        .await,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
            .unwrap();
    }
    for window in [TranscriptWindow::Tip, TranscriptWindow::Before(5)] {
        let page = gents_observe::client_projection::query::load_session_transcript_window_on(
            &access,
            "origin",
            Some(&amy),
            None,
            window,
            Some(20),
        )
        .await
        .unwrap();
        let items = render_transcript_rows(&ClientStore::default(), &page, "origin");
        assert_eq!(items.len(), 4);
        for (item, (expected, notification)) in
            items
                .iter()
                .zip([(success, true), (failure, true), (wake, false)])
        {
            assert!(matches!(item, RenderedTimelineItem::AutomatedInput {
                origin: RequestOriginView::BackgroundCompletion { notification: observed, .. },
                content: Some(content),
                ..
            } if content == expected && *observed == notification));
        }
        assert!(
            matches!(&items[3], RenderedTimelineItem::UserMessage { content: Some(content), .. } if content == wake)
        );
    }
    node.shutdown().await.unwrap();
}
