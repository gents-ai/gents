use crate::commands::send_chat_message;
use crate::tests::support::{served_desktop, submit_request};
use crate::types::ChatSendRequest;
use gents_protocol::request_admission::SIGNED_REQUEST_FIELDS;
use gents_protocol::request_input::{CapturedContext, CapturedContextKind, CapturedContextSource};
use gents_protocol::row::AgentRequestRow;

fn resend(node_did: &str, session_id: &str, request_id: &str) -> ChatSendRequest {
    ChatSendRequest {
        request_id: Some(request_id.into()),
        client_did: None,
        node_did: node_did.into(),
        agent_did: None,
        session_id: Some(session_id.into()),
        content: String::new(),
        captured_context: None,
        attachments: None,
        delivery: None,
        caused_by_source_doc_id: Some("closed-question".into()),
        answer: Some(gents_protocol::mailbox_question::MailboxQuestionAnswer {
            option_ids: vec!["yes".into()],
            ..Default::default()
        }),
        cwd: Some("/gents-test/removed-chat-folder".into()),
    }
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_resend_of_a_landed_request_confirms_before_any_new_send_check() {
    let served = served_desktop().await;
    let node = served.node_did().to_owned();
    submit_request(
        &served.core,
        &served.runtime,
        &served.agent,
        "landed-session",
        "landed",
    )
    .await;

    let confirmed = send_chat_message(&served.core, resend(&node, "landed-session", "landed"))
        .await
        .unwrap();
    assert_eq!(confirmed.request_id, "landed");
    assert_eq!(confirmed.session_id, "landed-session");
    assert_eq!(confirmed.node_did, node);
    assert_eq!(
        confirmed.agent_did.as_deref(),
        Some(served.agent.agent_did.as_str())
    );

    let held = served
        .core
        .send_message_with(
            gents_protocol::operations::request::MessageSendRoute {
                node_did: node.clone(),
                session_id: Some("landed-session".into()),
                request_id: Some("landed".into()),
            },
            async { anyhow::bail!("a held send does not prepare its message") },
        )
        .await
        .unwrap();
    assert_eq!(held.request_id, confirmed.request_id);
    let refused = send_chat_message(&served.core, resend(&node, "landed-session", "new-send"))
        .await
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("MailboxItem not found"),
        "a new send still runs its checks: {refused:#}"
    );
    served.shutdown().await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_landed_send_refuses_changed_authored_content_under_the_same_identity() {
    let served = served_desktop().await;
    let node = served.node_did().to_owned();
    let request = ChatSendRequest {
        agent_did: Some(served.agent.agent_did.clone()),
        content: "Original authored message".into(),
        cwd: None,
        answer: None,
        caused_by_source_doc_id: None,
        ..resend(&node, "bound-session", "bound")
    };
    let first = send_chat_message(&served.core, request.clone())
        .await
        .unwrap();
    assert_eq!(first.request_id, "bound");
    assert!(matches!(
        first.publication,
        crate::types::ChatPublication::Delivered
    ));
    let replay = send_chat_message(&served.core, request.clone())
        .await
        .unwrap();
    assert_eq!(replay.request_id, first.request_id);
    let changed = send_chat_message(
        &served.core,
        ChatSendRequest {
            content: "Different authored message".into(),
            ..request.clone()
        },
    )
    .await;
    let changed_delivery = send_chat_message(
        &served.core,
        ChatSendRequest {
            delivery: Some(gents_protocol::request_input::QueueDelivery::Steer),
            ..request.clone()
        },
    )
    .await;
    let response = served
        .runtime
        .user_access()
        .execute("{ AgentRequest { request_id content } }")
        .await
        .unwrap();
    let requests = response["data"]["AgentRequest"].as_array().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["request_id"], "bound");
    assert_eq!(requests[0]["content"], "Original authored message");

    // Replaying an identical ordinary message whose folder was removed after
    // landing still confirms via the retained canonical digest, while a
    // changed resend for that same identity is refused.
    let folder = tempfile::tempdir().unwrap();
    let folder_path = folder.path().to_string_lossy().into_owned();
    let with_folder = ChatSendRequest {
        request_id: Some("bound-folder".into()),
        agent_did: Some(served.agent.agent_did.clone()),
        content: "Folder-bound message".into(),
        cwd: Some(folder_path),
        answer: None,
        caused_by_source_doc_id: None,
        ..resend(&node, "bound-folder-session", "bound-folder")
    };
    let landed_folder = send_chat_message(&served.core, with_folder.clone())
        .await
        .unwrap();
    assert_eq!(landed_folder.request_id, "bound-folder");
    drop(folder);
    let replayed_after_folder_removed = send_chat_message(&served.core, with_folder.clone())
        .await
        .unwrap();
    assert_eq!(replayed_after_folder_removed.request_id, "bound-folder");
    let changed_after_folder_removed = send_chat_message(
        &served.core,
        ChatSendRequest {
            content: "Changed after folder removal".into(),
            ..with_folder
        },
    )
    .await;

    served.shutdown().await;
    assert!(changed.is_err(), "changed content recovered {changed:?}");
    assert!(
        changed_delivery.is_err(),
        "changed delivery recovered {changed_delivery:?}"
    );
    assert!(
        changed_after_folder_removed.is_err(),
        "changed resend after folder removal recovered {changed_after_folder_removed:?}"
    );
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_signed_capture_at_the_editor_limit_binds_even_its_last_character() {
    let served = served_desktop().await;
    let capture = CapturedContext {
        kind: CapturedContextKind::File,
        source: CapturedContextSource::Editor,
        captured_at: "2026-10-27T00:00:00Z".into(),
        uri: Some("file:///workspace/context.txt".into()),
        terminal_name: None,
        workspace_uri: None,
        version: Some(1),
        unsaved: true,
        range: None,
        content: "🌍".repeat(32_768),
    };
    assert_eq!(capture.content.encode_utf16().count(), 65_536);
    let request = ChatSendRequest {
        agent_did: Some(served.agent.agent_did.clone()),
        captured_context: Some(vec![capture.clone()]),
        cwd: None,
        answer: None,
        caused_by_source_doc_id: None,
        ..resend(served.node_did(), "capture-session", "capture")
    };
    let first = send_chat_message(&served.core, request.clone())
        .await
        .unwrap();
    let replay = send_chat_message(&served.core, request.clone())
        .await
        .unwrap();
    assert!(matches!(
        first.publication,
        crate::types::ChatPublication::Delivered
    ));
    assert_eq!(first.request_id, replay.request_id);

    let mut extended = request.clone();
    extended.captured_context.as_mut().unwrap()[0]
        .content
        .push('x');
    assert!(send_chat_message(&served.core, extended).await.is_err());
    let mut changed = request;
    let content = &mut changed.captured_context.as_mut().unwrap()[0].content;
    content.pop();
    content.push('🌎');
    assert!(send_chat_message(&served.core, changed).await.is_err());

    let response = served
        .runtime
        .user_access()
        .execute(&format!("{{ AgentRequest {{ {SIGNED_REQUEST_FIELDS} }} }}"))
        .await
        .unwrap();
    let rows = response["data"]["AgentRequest"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let row: AgentRequestRow = serde_json::from_value(rows[0].clone()).unwrap();
    gents_store::identity::request_receipt::verify_request_receipt_signature(&row).unwrap();
    assert_eq!(row.input.unwrap().captured_context, [capture]);
    served.shutdown().await;
}
