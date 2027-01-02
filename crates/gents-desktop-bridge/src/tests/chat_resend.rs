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
        question_id: None,
        answer: None,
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
        format!("{refused:#}").contains("The chat folder must be an existing folder"),
        "a new send still runs its checks: {refused:#}"
    );
    served.shutdown().await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn remote_chat_preserves_a_folder_the_desktop_cannot_open() {
    let served = served_desktop().await;
    let mut remote = served.core.runtime_connections().remove(0);
    remote.local_node_home = None;
    served.core.connect_runtime(remote).await.unwrap();
    let request = ChatSendRequest {
        agent_did: Some(served.agent.agent_did.clone()),
        content: "Read the remote workspace".into(),
        ..resend(served.node_did(), "remote-session", "remote-request")
    };
    let result = send_chat_message(&served.core, request.clone())
        .await
        .unwrap();
    assert!(matches!(
        result.publication,
        crate::types::ChatPublication::Delivered
    ));
    let response = served
        .runtime
        .user_access()
        .execute(&format!("{{ AgentRequest {{ {SIGNED_REQUEST_FIELDS} }} }}"))
        .await
        .unwrap();
    let row: AgentRequestRow =
        serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
    gents_store::identity::request_receipt::verify_request_receipt_signature(&row).unwrap();
    assert_eq!(row.input.unwrap().cwd, request.cwd);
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

fn colour() -> gents_protocol::question::Question {
    serde_json::from_value(serde_json::json!({
        "prompt": "Which colour?",
        "options": [{"id": "blue", "label": "Blue"}, {"id": "green", "label": "Green"}],
    }))
    .unwrap()
}

/// Files `colour()` as `agent`, put to the desktop's User in `session_id`.
async fn ask(
    core: &crate::client_runtime::ClientRuntime,
    runtime: &gents::client_test_support::ServedRuntimeHome,
    agent: &gents_protocol::agent_identity::AgentIdentityBinding,
    session_id: &str,
) -> String {
    ask_at(
        core,
        runtime,
        agent,
        session_id,
        "asking",
        runtime.node_did(),
    )
    .await
}

/// As `ask`, asked in `request_id`, with the question naming `node_did` as
/// the runtime it belongs to.
async fn ask_at(
    core: &crate::client_runtime::ClientRuntime,
    runtime: &gents::client_test_support::ServedRuntimeHome,
    agent: &gents_protocol::agent_identity::AgentIdentityBinding,
    session_id: &str,
    request_id: &str,
    node_did: &str,
) -> String {
    let question = colour();
    let (_, row) = gents_session::session::question::file(
        &runtime.agent_access(agent).await,
        gents_session::session::question::FileQuestion {
            node_did,
            addressee_did: core.node_identity().did(),
            session_id,
            request_id,
            request_doc_id: request_id,
            title: "Colour",
            question: &question,
            occasion: None,
        },
    )
    .await
    .unwrap();
    row.doc_id
}

fn observe(
    core: &crate::client_runtime::ClientRuntime,
    node_did: &str,
    question_id: &str,
) -> crate::types::QuestionObservationRequest {
    crate::types::QuestionObservationRequest {
        client_did: core.node_identity().did().to_owned(),
        node_did: node_did.to_owned(),
        question_id: question_id.to_owned(),
    }
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_withdrawn_question_observes_as_settled() {
    let served = served_desktop().await;
    let node = served.node_did().to_owned();
    let question_id = ask(
        &served.core,
        &served.runtime,
        &served.agent,
        "withdrawn-session",
    )
    .await;
    gents_session::session::question::withdraw(
        &served.runtime.agent_access(&served.agent).await,
        &question_id,
    )
    .await
    .unwrap();
    let withdrawn = crate::commands::observe_question(
        &served.core,
        &observe(&served.core, &node, &question_id),
    )
    .await
    .unwrap()
    .expect("a withdrawn question stays readable");
    assert!(!withdrawn.question.answered);
    assert_eq!(withdrawn.question.status, "withdrawn");
    assert!(withdrawn.terminal);
    assert!(
        crate::commands::observe_question(&served.core, &observe(&served.core, &node, "missing"))
            .await
            .unwrap()
            .is_none(),
        "a question the node does not hold is not settled"
    );
    served.shutdown().await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_question_is_observed_only_by_its_reader_and_at_its_own_runtime() {
    let served = served_desktop().await;
    let node = served.node_did().to_owned();
    let question_id = ask(
        &served.core,
        &served.runtime,
        &served.agent,
        "observed-session",
    )
    .await;
    let another_reader = crate::commands::observe_question(
        &served.core,
        &crate::types::QuestionObservationRequest {
            client_did: served.runtime.node_did().to_owned(),
            ..observe(&served.core, &node, &question_id)
        },
    )
    .await
    .unwrap_err();
    assert_eq!(another_reader.to_string(), "the question reader changed");

    let elsewhere = ask_at(
        &served.core,
        &served.runtime,
        &served.agent,
        "observed-session",
        "asking-elsewhere",
        served.core.node_identity().did(),
    )
    .await;
    let another_runtime =
        crate::commands::observe_question(&served.core, &observe(&served.core, &node, &elsewhere))
            .await
            .unwrap_err();
    assert_eq!(
        another_runtime.to_string(),
        "question belongs to another runtime"
    );
    served.shutdown().await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn send_chat_message_answers_an_open_question_with_signed_evidence() {
    let served = served_desktop().await;
    let node = served.node_did().to_owned();
    let question_id = ask(
        &served.core,
        &served.runtime,
        &served.agent,
        "answer-session",
    )
    .await;
    let observed = crate::commands::observe_question(
        &served.core,
        &observe(&served.core, &node, &question_id),
    )
    .await
    .unwrap()
    .expect("open question");
    assert!(!observed.terminal);

    let answer = gents_protocol::question::QuestionResponse {
        option_ids: vec!["blue".into()],
        free_text: None,
        skip: false,
    };
    let result = send_chat_message(
        &served.core,
        ChatSendRequest {
            request_id: Some("answer-req".into()),
            client_did: Some(served.core.node_identity().did().to_owned()),
            node_did: node.clone(),
            agent_did: Some(served.agent.agent_did.clone()),
            session_id: Some("answer-session".into()),
            content: String::new(),
            captured_context: None,
            attachments: None,
            delivery: None,
            question_id: Some(question_id.clone()),
            answer: Some(answer.clone()),
            cwd: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(result.request_id, "answer-req");
    assert_eq!(result.session_id, "answer-session");

    let response = served
        .runtime
        .user_access()
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "answer-req" }} }}) {{ {SIGNED_REQUEST_FIELDS} }} }}"#
        ))
        .await
        .unwrap();
    let rows = response["data"]["AgentRequest"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let row: AgentRequestRow = serde_json::from_value(rows[0].clone()).unwrap();
    gents_store::identity::request_receipt::verify_request_receipt_signature(&row).unwrap();
    assert_eq!(
        row.caused_by_source_doc_id.as_deref(),
        Some(question_id.as_str())
    );
    let reply = row
        .input
        .as_ref()
        .and_then(|input| input.question_reply.as_ref())
        .expect("signed question_reply evidence");
    assert_eq!(reply.source_doc_id, question_id);
    assert_eq!(reply.question_hash, observed.question.question_hash);
    assert_eq!(reply.answer, answer);
    let view = crate::snapshot::question_reply_view(&row).expect("reply view");
    assert_eq!(view.source_doc_id, question_id);
    assert_eq!(view.answer, Some(answer));
    served.shutdown().await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_refused_question_reply_does_not_block_subsequent_chat_messages_on_the_node() {
    let served = served_desktop().await;
    let node = served.node_did().to_owned();
    let question_id = ask(
        &served.core,
        &served.runtime,
        &served.agent,
        "stale-question-session",
    )
    .await;
    gents_session::session::question::withdraw(
        &served.runtime.agent_access(&served.agent).await,
        &question_id,
    )
    .await
    .unwrap();

    let refused = send_chat_message(
        &served.core,
        ChatSendRequest {
            request_id: Some("stale-answer-req".into()),
            client_did: Some(served.core.node_identity().did().to_owned()),
            node_did: node.clone(),
            agent_did: Some(served.agent.agent_did.clone()),
            session_id: Some("stale-question-session".into()),
            content: String::new(),
            captured_context: None,
            attachments: None,
            delivery: None,
            question_id: Some(question_id.clone()),
            answer: Some(gents_protocol::question::QuestionResponse {
                option_ids: vec!["blue".into()],
                free_text: None,
                skip: false,
            }),
            cwd: None,
        },
    )
    .await
    .unwrap_err();
    let bridge = gents_store::client_error::BridgeError::classify_transport_error(refused);
    assert_eq!(
        bridge.code,
        gents_store::client_error::BridgeErrorCode::InvalidArgument,
        "refused question reply should return a typed error: {bridge:?}"
    );

    let pending = gents_store::client_journal::outbox::pending(
        served.core.journal_store(),
        served.core.node_identity().did(),
        &node,
    )
    .await
    .unwrap();
    assert!(
        pending.is_empty(),
        "refused question reply must not remain pending in outbox: {pending:?}"
    );

    let followup = send_chat_message(
        &served.core,
        ChatSendRequest {
            request_id: Some("after-refused-question".into()),
            client_did: Some(served.core.node_identity().did().to_owned()),
            node_did: node.clone(),
            agent_did: Some(served.agent.agent_did.clone()),
            session_id: Some("stale-question-session".into()),
            content: "Proceeding with a regular message".into(),
            captured_context: None,
            attachments: None,
            delivery: None,
            question_id: None,
            answer: None,
            cwd: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(followup.request_id, "after-refused-question");
    assert!(matches!(
        followup.publication,
        crate::types::ChatPublication::Delivered
    ));
    served.shutdown().await;
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn whitespace_question_id_keeps_ordinary_replay_binding_and_answer_requires_session_id() {
    let served = served_desktop().await;
    let node = served.node_did().to_owned();
    let missing_session = send_chat_message(
        &served.core,
        ChatSendRequest {
            request_id: Some("missing-session-answer".into()),
            client_did: Some(served.core.node_identity().did().to_owned()),
            node_did: node.clone(),
            agent_did: Some(served.agent.agent_did.clone()),
            session_id: None,
            content: String::new(),
            captured_context: None,
            attachments: None,
            delivery: None,
            question_id: Some("q-1".into()),
            answer: Some(gents_protocol::question::QuestionResponse {
                option_ids: vec!["blue".into()],
                free_text: None,
                skip: false,
            }),
            cwd: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        missing_session
            .to_string()
            .contains("a session id is required to send an answer"),
        "{missing_session:#}"
    );

    let first = send_chat_message(
        &served.core,
        ChatSendRequest {
            request_id: Some("whitespace-qid".into()),
            client_did: Some(served.core.node_identity().did().to_owned()),
            node_did: node.clone(),
            agent_did: Some(served.agent.agent_did.clone()),
            session_id: Some("whitespace-session".into()),
            content: "Original".into(),
            captured_context: None,
            attachments: None,
            delivery: None,
            question_id: None,
            answer: None,
            cwd: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(first.request_id, "whitespace-qid");

    let spoofed = send_chat_message(
        &served.core,
        ChatSendRequest {
            request_id: Some("whitespace-qid".into()),
            client_did: Some(served.core.node_identity().did().to_owned()),
            node_did: node.clone(),
            agent_did: Some(served.agent.agent_did.clone()),
            session_id: Some("whitespace-session".into()),
            content: "Mutated content".into(),
            captured_context: None,
            attachments: None,
            delivery: None,
            question_id: Some("   ".into()),
            answer: None,
            cwd: None,
        },
    )
    .await;
    assert!(
        spoofed.is_err(),
        "whitespace-only question_id must not bypass ordinary_replay binding: {spoofed:?}"
    );
    served.shutdown().await;
}
