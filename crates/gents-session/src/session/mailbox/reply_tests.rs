use super::*;
use gents_protocol::row::AgentRequest;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::node_scope::ContextCalls as _;

async fn signed_reply(
    node: &EmbeddedNode,
    identity: &KeyIdentity,
    item: &MailboxItem,
    id: &str,
) -> AgentRequest {
    persisted_reply(node, identity, item, id, false).await
}

async fn persisted_reply(
    node: &EmbeddedNode,
    identity: &KeyIdentity,
    item: &MailboxItem,
    id: &str,
    tamper_signature: bool,
) -> AgentRequest {
    persisted_request(
        node,
        identity,
        Some(&item.doc_id),
        id,
        tamper_signature,
        "Approved",
        None,
    )
    .await
}

async fn persisted_request(
    node: &EmbeddedNode,
    identity: &KeyIdentity,
    source_doc_id: Option<&str>,
    id: &str,
    tamper_signature: bool,
    content: &str,
    question_reply: Option<&gents_protocol::mailbox_question::MailboxQuestionReply>,
) -> AgentRequest {
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestScope,
    };
    let context = defra_core::RequestContext::default().with_identity(Some(
        gents_store::test_support::fixture_root().did().to_owned(),
    ));
    for permission in [
        acp::nac::NodePermission::CollectionGet,
        acp::nac::NodePermission::DocumentRead,
        acp::nac::NodePermission::DocumentUpdate,
    ] {
        node.add_nac_actor_relationship_as(&context, permission.as_str(), identity.did())
            .await
            .unwrap();
    }
    let mut create = AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        id,
        RequestScope::new(
            gents_store::test_support::fixture_root().did(),
            identity.did(),
            gents_store::test_support::fixture_agent(tests::AGENT_NONCE).did(),
            "session-1",
        ),
        content,
        "interactive",
        Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        AgentRequestAdmissionRecord::local_self(identity.did()),
    );
    create.caused_by_source_doc_id = source_doc_id.map(str::to_owned);
    create.input.question_reply = question_reply.cloned();
    crate::request::admission::sign_agent_request_create(identity, &mut create)
        .await
        .unwrap();
    if tamper_signature {
        create.content = "Tampered after signing".into();
    }
    let response = node
        .execute(
            &gents_store::test_support::filed_rows(node, &create.graphql_mutation().unwrap()).await,
        )
        .await;
    let doc = single_mutation_document(&response, "create_AgentRequest")
        .unwrap()
        .unwrap();
    let doc_id = doc["_docID"].as_str().unwrap();
    let session = node
        .execute(r#"{ AgentSession(filter: { session_id: { _eq: "session-1" } }) { _docID } }"#)
        .await;
    let session = gents_store::graphql::rows::<Value>(&session, "AgentSession")
        .unwrap()
        .remove(0);
    node.add_dac_actor_relationship_by(
        gents_store::test_support::fixture_root().did(),
        "AgentSession",
        session["_docID"].as_str().unwrap(),
        "working_agent",
        gents_store::test_support::fixture_agent(tests::AGENT_NONCE).did(),
    )
    .await
    .unwrap();
    node.add_dac_actor_relationship_by(
        gents_store::test_support::fixture_root().did(),
        "AgentRequest",
        doc_id,
        "working_agent",
        gents_store::test_support::fixture_agent(tests::AGENT_NONCE).did(),
    )
    .await
    .unwrap();
    let query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ {} }} }}"#,
        escape_graphql_string(doc_id),
        gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
    );
    let response = node.execute(&query).await;
    let record = rows::<gents_protocol::row::AgentRequestRow>(&response, "AgentRequest")
        .unwrap()
        .remove(0);
    AgentRequest::try_from(record).unwrap()
}

async fn stored_rows(node: &Arc<EmbeddedNode>, requester: &str) -> Vec<Value> {
    let mut rows = tests::list_as_creator(node, requester, None)
        .await
        .unwrap()
        .iter()
        .map(super::notification_tests::stored_value)
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| left["_docID"].as_str().cmp(&right["_docID"].as_str()));
    rows
}

async fn claim(node: &Arc<EmbeddedNode>, request: &AgentRequest, abort: bool) -> Result<()> {
    gents_store::test_support::fixture_agent_access(node, tests::AGENT_NONCE).transact_write("test.mailbox_reply", |txn| Box::pin(async move {
        let mutation = format!(r#"mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ lifecycle_state: "claimed" }}) {{ _docID }} }}"#,
            escape_graphql_string(&request.doc_id));
        txn.execute_local_response(&mutation).await?;
        claim_reply_in_txn(txn, request, &Utc::now().to_rfc3339()).await?;
        anyhow::ensure!(!abort, "injected transaction failure");
        Ok(())
    })).await
}

async fn stored_lifecycle(node: &EmbeddedNode, request: &AgentRequest) -> String {
    let query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ lifecycle_state }} }}"#,
        escape_graphql_string(&request.doc_id)
    );
    rows::<Value>(&node.execute(&query).await, "AgentRequest").unwrap()[0]["lifecycle_state"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[nuclei::test]
async fn signed_reply_claim_rolls_back_and_rejects_replay_and_dismissal() {
    let node = tests::test_node().await;
    let temp = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(temp.path().join("reply.key"), None).unwrap();
    let mut context = tests::context(identity.did());
    context.node_did = gents_store::test_support::fixture_root().did().into();
    let item = tests::stamp_create(
        &node,
        &context,
        tests::args(MailboxAction::StartRequest, "approval"),
    )
    .await
    .unwrap();
    let request = signed_reply(&node, &identity, &item, "approved-request").await;
    let forged = persisted_reply(&node, &identity, &item, "forged-request", true).await;
    assert!(crate::request::lifecycle::is_claim_admission_error(
        &claim(&node, &forged, false).await.unwrap_err()
    ));
    assert_eq!(stored_lifecycle(&node, &forged).await, "pending");
    assert!(claim(&node, &request, true).await.is_err());
    assert_eq!(stored_lifecycle(&node, &request).await, "pending");
    assert_eq!(
        tests::load_as_creator(&node, &item.doc_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "open"
    );
    assert_eq!(
        sweep_open_mailbox_items(
            &node,
            gents_store::test_support::fixture_root().did(),
            &[gents_store::test_support::fixture_agent(tests::AGENT_NONCE)],
            None
        )
        .await
        .unwrap()
        .report
        .acted,
        0
    );
    claim(&node, &request, false).await.unwrap();
    claim(&node, &request, false).await.unwrap();
    let replay = signed_reply(&node, &identity, &item, "replayed-request").await;
    let error = claim(&node, &replay, false).await.unwrap_err();
    assert!(crate::request::lifecycle::is_claim_admission_error(&error));
    assert_eq!(stored_lifecycle(&node, &replay).await, "pending");
    let stored = tests::load_as_creator(&node, &item.doc_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.resolved_doc_id.as_deref(),
        Some(request.doc_id.as_str())
    );
    let declined = tests::stamp_create(
        &node,
        &context,
        tests::args(MailboxAction::StartRequest, "declined"),
    )
    .await
    .unwrap();
    let denied = signed_reply(&node, &identity, &declined, "declined-request").await;
    tests::dismiss_as_creator(&node, &declined.doc_id)
        .await
        .unwrap();
    assert!(crate::request::lifecycle::is_claim_admission_error(
        &claim(&node, &denied, false).await.unwrap_err()
    ));
    assert_eq!(
        tests::load_as_creator(&node, &declined.doc_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "dismissed"
    );
    let raced = tests::stamp_create(
        &node,
        &context,
        tests::args(MailboxAction::StartRequest, "competing-replies"),
    )
    .await
    .unwrap();
    let first = signed_reply(&node, &identity, &raced, "first-reply").await;
    let second = signed_reply(&node, &identity, &raced, "second-reply").await;
    let (first_result, second_result) =
        nuclei::join!(claim(&node, &first, false), claim(&node, &second, false));
    assert_ne!(first_result.is_ok(), second_result.is_ok());
    let (winner, loser) = if first_result.is_ok() {
        (&first, &second)
    } else {
        (&second, &first)
    };
    assert_eq!(stored_lifecycle(&node, winner).await, "claimed");
    assert_eq!(stored_lifecycle(&node, loser).await, "pending");
    assert_eq!(
        tests::load_as_creator(&node, &raced.doc_id)
            .await
            .unwrap()
            .unwrap()
            .resolved_doc_id
            .as_deref(),
        Some(winner.doc_id.as_str())
    );
}

#[nuclei::test]
async fn modern_questions_require_correlated_replies_and_preserve_skip_claims() {
    use gents_protocol::mailbox_question::{MailboxQuestion, MailboxQuestionAnswer};
    let node = tests::test_node().await;
    let temp = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(temp.path().join("questions.key"), None).unwrap();
    let mut context = tests::context(identity.did());
    context.node_did = gents_store::test_support::fixture_root().did().into();
    for optional in [false, true] {
        let payload = json!({
            "version": 2, "prompt": "Any further constraints?", "options": [],
            "allow_free_text": true, "optional": optional,
        })
        .to_string();
        let question = MailboxQuestion::from_payload(&payload).unwrap();
        let mut args = tests::args(MailboxAction::StartRequest, &format!("question-{optional}"));
        args.payload = Some(payload);
        let item = tests::stamp_create(&node, &context, args).await.unwrap();
        let error = tests::dismiss_as_creator(&node, &item.doc_id)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("original item"));
        assert_eq!(
            tests::load_as_creator(&node, &item.doc_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "open"
        );
        let skipped = question.reply_content(
            "Constraints",
            &MailboxQuestionAnswer {
                skip: Some(true),
                ..Default::default()
            },
        );
        assert_eq!(skipped.is_ok(), optional);
        let answer = MailboxQuestionAnswer {
            question_hash: Some(
                gents_protocol::mailbox_question::question_source_hash(
                    &item.title,
                    item.summary.as_deref(),
                    item.payload.as_deref().unwrap(),
                    item.request_id.as_deref(),
                )
                .unwrap(),
            ),
            skip: optional.then_some(true),
            free_text: (!optional).then(|| "Keep the existing data".into()),
            ..Default::default()
        };
        let content = question.reply_content(&item.title, &answer).unwrap();
        let evidence = gents_protocol::mailbox_question::MailboxQuestionReply::new(
            &item.doc_id,
            &item.title,
            item.summary.as_deref(),
            item.payload.as_deref().unwrap(),
            item.request_id.as_deref(),
            answer,
        )
        .unwrap();
        let request = persisted_request(
            &node,
            &identity,
            Some(&item.doc_id),
            &format!("reply-{optional}"),
            false,
            &content,
            Some(&evidence),
        )
        .await;
        assert_eq!(request.content, content);
        let mut stale = item.clone();
        stale.summary = Some("A changed decision context".into());
        assert!(reply::validate_reply_claim(&stale, &request, true, true, true).is_err());
        let mut missing = request.clone();
        missing.input.question_reply = None;
        assert!(reply::validate_reply_claim(&item, &missing, true, true, true).is_err());
        assert!(claim(&node, &request, true).await.is_err());
        assert_eq!(
            tests::load_as_creator(&node, &item.doc_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "open"
        );
        claim(&node, &request, false).await.unwrap();
        claim(&node, &request, false).await.unwrap();
        let observed = tests::dismiss_as_creator(&node, &item.doc_id)
            .await
            .unwrap();
        assert_eq!(observed.status, "acted");
        let mut changed_after_claim = observed.clone();
        changed_after_claim.summary = Some("Later context".into());
        assert!(
            reply::validate_reply_claim(&changed_after_claim, &request, true, false, false).is_ok()
        );
        assert_eq!(
            observed.resolved_doc_id.as_deref(),
            Some(request.doc_id.as_str())
        );
        let replay = signed_reply(&node, &identity, &item, &format!("replay-{optional}")).await;
        assert!(claim(&node, &replay, false).await.is_err());
        assert_eq!(stored_lifecycle(&node, &replay).await, "pending");
    }
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn modeled_handoff_positive_sequence_maps_to_native_owners() {
    use crate::request::lifecycle::{
        ClaimOutcome, ExecutionOrigin, RequestLifecycle, RequestTerminalOutcome, TerminalizeResult,
    };
    use crate::request::streaming::DefraStreamWriter;
    use std::time::Duration;

    for case in gents_lean_vocab::families::mailbox_handoff_contracts_linked::cases() {
        let modeled = &case.input;
        assert_eq!(modeled.request_id, modeled.producer_request_id);
        assert_eq!(modeled.request_id, modeled.tool_request_id);
        assert_eq!(modeled.producer_node_did, modeled.question_node_did);
        assert_eq!(
            modeled.producer_requester_did,
            modeled.question_requester_did
        );
        let node = tests::test_node().await;
        let temp = tempfile::tempdir().unwrap();
        let identity = KeyIdentity::load_or_create(temp.path().join("handoff.key"), None).unwrap();
        let producer = persisted_request(
            &node,
            &identity,
            None,
            "producer-request",
            false,
            "Approved",
            None,
        )
        .await;
        let mut lifecycle = RequestLifecycle::new_with_execution_binding(
            node.clone(),
            producer.clone(),
            60,
            ExecutionOrigin::Interactive,
            "handoff-test",
        );
        lifecycle
            .bind_managed_agent(
                gents_store::test_support::fixture_agent(tests::AGENT_NONCE).as_ref(),
            )
            .unwrap();
        assert_eq!(
            lifecycle.claim_with_identity().await.unwrap(),
            ClaimOutcome::Claimed
        );
        let writer =
            DefraStreamWriter::new_for_lifecycle(node.clone(), &lifecycle, Duration::ZERO).unwrap();
        lifecycle.begin_owned_execution(&writer).await.unwrap();

        let context = tests::context(identity.did());
        let access = gents_store::test_support::fixture_agent_access(&node, tests::AGENT_NONCE);
        let notification_identity = NotificationIdentity::Condition {
            key: "condition-key".into(),
        };
        let source_id = notification_identity
            .source_id(
                &context.node_did,
                &context.requester_did,
                &context.agent_did,
                &producer.request_id,
            )
            .unwrap();
        let filing = |request_id: String, title: &str| FileMailboxItemArgs {
            kind: serde_json::from_value(json!(modeled.kind)).unwrap(),
            action: serde_json::from_value(json!(modeled.action)).unwrap(),
            title: title.to_owned(),
            summary: None,
            payload: None,
            source_kind: MailboxSourceKind::Agent,
            source_id: source_id.clone(),
            session_id: None,
            request_id: Some(request_id),
            cause_doc_id: None,
            expected_collection: None,
            parent_item_id: None,
            deadline_at: None,
        };
        let request_of = |modeled_request: u64| {
            if modeled_request == modeled.producer_request_id {
                producer.request_id.clone()
            } else {
                format!("request-{modeled_request}")
            }
        };
        for prior in &modeled.prior {
            let stored = stamp_notification(
                &node,
                &access,
                &context,
                filing(request_of(prior.request_id), &prior.content),
                &notification_identity,
                MAILBOX_CLOSE_COLLECTIONS,
            )
            .await
            .unwrap()
            .item;
            if !prior.is_open {
                tests::dismiss_as_creator(&node, &stored.doc_id)
                    .await
                    .unwrap();
            }
        }
        let rows_before = stored_rows(&node, identity.did()).await;
        let receipt = match stamp_notification(
            &node,
            &access,
            &context,
            filing(producer.request_id.clone(), &modeled.content),
            &notification_identity,
            MAILBOX_CLOSE_COLLECTIONS,
        )
        .await
        {
            Ok(receipt) => receipt,
            Err(error) => {
                assert!(
                    error
                        .downcast_ref::<notification::MailboxFilingRefusal>()
                        .is_some(),
                    "{error:#}"
                );
                assert_eq!(stored_rows(&node, identity.did()).await, rows_before);
                node.shutdown().await.expect("shut down test node");
                case.check(
                    gents_lean_vocab::families::mailbox_handoff_contracts_linked::HandoffOutput {
                        handoff_accepted: false,
                        stored_open_receipt: false,
                        linked_reply_accepted: false,
                    },
                );
                continue;
            }
        };
        let receipt = serde_json::to_value(receipt).unwrap();
        let created = receipt["outcome"] == "created";
        let mailbox_doc_id = receipt["item"]["_docID"].as_str().unwrap();
        let filed = tests::load_as_creator(&node, mailbox_doc_id)
            .await
            .unwrap()
            .unwrap();
        let returned: MailboxItem = serde_json::from_value(receipt["item"].clone()).unwrap();
        assert_eq!(
            super::notification_tests::stored_value(&filed),
            super::notification_tests::stored_value(&returned)
        );
        let stored_open_receipt = filed.status == "open";
        assert_eq!(
            filed.request_id.as_deref(),
            Some(producer.request_id.as_str())
        );
        assert_eq!(
            filed.session_id.as_deref(),
            Some(producer.session_id.as_str())
        );

        let handoff_accepted = created
            && lifecycle
                .terminalize_owned(
                    RequestTerminalOutcome::Completed,
                    gents_protocol::output::TerminalOutput::NoMessage,
                    None,
                )
                .await
                .unwrap()
                == TerminalizeResult::Won;
        assert_eq!(
            tests::load_as_creator(&node, mailbox_doc_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "open"
        );

        assert_eq!(modeled.session_id, modeled.reply_session_id);
        assert_eq!(
            modeled.reply_bound_session_id.as_deref(),
            Some(modeled.session_id.as_str())
        );
        let source = if modeled.reply_source_doc_id == modeled.mailbox_doc_id {
            mailbox_doc_id
        } else {
            modeled.reply_source_doc_id.as_str()
        };
        let reply = persisted_request(
            &node,
            &identity,
            Some(source),
            "reply-request",
            false,
            "Approved",
            None,
        )
        .await;
        assert_ne!(reply.doc_id, producer.doc_id);
        assert_eq!(reply.session_id, producer.session_id);
        assert_eq!(reply.caused_by_source_doc_id.as_deref(), Some(source));
        let mut reply_lifecycle = RequestLifecycle::new_with_execution_binding(
            node.clone(),
            reply.clone(),
            60,
            ExecutionOrigin::Interactive,
            "handoff-test",
        );
        reply_lifecycle
            .bind_managed_agent(
                gents_store::test_support::fixture_agent(tests::AGENT_NONCE).as_ref(),
            )
            .unwrap();
        let claimed = matches!(
            reply_lifecycle.claim_with_identity().await,
            Ok(ClaimOutcome::Claimed)
        );
        let consumed = tests::load_as_creator(&node, mailbox_doc_id)
            .await
            .unwrap()
            .unwrap();
        let linked_reply_accepted = claimed
            && consumed.status == "acted"
            && consumed.resolved_doc_id.as_deref() == Some(reply.doc_id.as_str());
        node.shutdown().await.expect("shut down test node");
        case.check(
            gents_lean_vocab::families::mailbox_handoff_contracts_linked::HandoffOutput {
                handoff_accepted,
                stored_open_receipt,
                linked_reply_accepted,
            },
        );
    }
}

#[test]
fn generated_reply_cases_drive_claim_validation() {
    gents_lean_vocab::families::mailbox_reply_contracts_claim::replay::<String, MailboxStatus>(
        |case| {
            let item: MailboxItem = serde_json::from_value(json!({
                "_docID": case.mailbox_doc_id, "item_key": "notice",
                "requester_did": "owner", "node_did": "agent", "status": case.status,
                "kind": "gate", "action": case.handling, "title": "Repair",
                "source_kind": "session", "source_id": "source",
                "target_node_did": case.target_node_did,
                "target_agent_did": case.target_agent_did,
                "session_id": case.bound_session_id,
                "resolved_doc_id": case.resolved_doc_id, "created_at": "2026-01-01T00:00:00Z"
            }))
            .unwrap();
            let mut request = AgentRequest::try_from(
                serde_json::from_value::<gents_protocol::row::AgentRequestRow>(json!({
                    "_docID": case.request_doc_id, "request_id": "request",
                    "purpose": "normal",
                    "node_did": case.node_did, "requester_did": case.requester_did,
                    "agent_did": case.agent_did, "session_id": case.session_id,
                    "caused_by_source_doc_id": case.source_doc_id,
                    "execution_origin": if case.interactive { "interactive" } else { "event" },
                    "content": "Approved", "created_at": "2026-01-01T00:00:00Z"
                }))
                .unwrap(),
            )
            .unwrap();
            request.requester_did = Some(case.requester_did.clone());
            if !case.question_current {
                request.input.question_reply =
                    Some(gents_protocol::mailbox_question::MailboxQuestionReply {
                        question_version: None,
                        source_doc_id: "other-question".into(),
                        question_hash: "invalid".into(),
                        answer: Default::default(),
                    });
            }
            let post = reply::validate_reply_claim(
                &item,
                &request,
                case.authenticated,
                case.recipient_authorized,
                case.deadline_valid,
            )
            .ok();
            gents_lean_vocab::families::mailbox_reply_contracts_claim::ClaimOutput {
                accepted: post.is_some(),
                post_status: post.as_ref().map(|post| post.status),
                post_resolved_doc_id: post.map(|post| post.resolved_doc_id),
            }
        },
    );
}
