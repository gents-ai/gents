use super::*;
use crate::request::lifecycle::{
    ClaimOutcome, ExecutionOrigin, RequestTerminalOutcome, TerminalizeResult,
};
use crate::session::mailbox::{
    stamp_create_with_access, FileMailboxItemArgs, MailboxAnswerScope, MailboxSourceKind,
    MailboxStampContext, MailboxTool, MAILBOX_CLOSE_COLLECTIONS,
};
use gents_documents::mailbox_write_decl::{
    MailboxAction, MailboxKind, MailboxNotificationPolicy, MailboxWriteOutcome,
};
use gents_loop::tool::{bind_request_tools, ToolDyn};
use gents_store::config_client::NodePermission;

use crate::test_support::delegated_local_access;

struct ReplyTarget<'a> {
    context: &'a MailboxStampContext,
    session_doc: &'a str,
    agent_doc: &'a str,
}

async fn submit_mailbox_reply(
    signed_home: &gents_documents::test_support::SignedHome,
    binding: &gents_protocol::agent_identity::AgentIdentityBinding,
    identity: &KeyIdentity,
    access: &ConfigAccess,
    target: &ReplyTarget<'_>,
    item: &crate::session::mailbox::MailboxItem,
    request_id: &str,
) -> anyhow::Result<crate::test_support::ClaimedRequest> {
    let context = target.context;
    let session_id = context
        .session_id
        .as_deref()
        .context("mailbox reply requires a session")?;
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        request_id,
        RequestScope::new(
            &context.node_did,
            &context.requester_did,
            &context.agent_did,
            session_id,
        ),
        "Approved",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(identity.did()),
    );
    create.session_doc_id = Some(target.session_doc.to_owned());
    create.agent_doc_id = Some(target.agent_doc.to_owned());
    create.caused_by_source_doc_id = Some(item.doc_id.clone());
    crate::request::admission::sign_agent_request_create(identity, &mut create).await?;
    submit_client_request(access, &create)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let escaped = gents_store::graphql::escape_graphql_string(request_id);
    let response = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{request_id: {{_eq: "{escaped}"}}}}) {{ _docID }} }}"#
        ))
        .await?;
    let doc_id = response["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .context("submitted mailbox reply has no document ID")?
        .to_owned();
    Ok(
        crate::test_support::ClaimedRequest::existing(signed_home, binding, &doc_id)
            .drive(crate::test_support::Stage::Admitted)
            .await,
    )
}

#[nuclei::test]
async fn delegated_http_claim_routes_mailbox_to_immediate_signer() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let db = gents_store::test_support::TestStore::start(
        "delegated-http-claim-routes-mailbox-to",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let runtime = db.node_identity.clone();
    let signed_home = gents_documents::test_support::SignedHome::enroll(db, "mailbox-owner").await;
    let node = signed_home.store.node.clone();
    let binding = signed_home
        .create_agent(
            "Mailbox fixture agent",
            &gents_documents::test_support::AdmitAllProfiles,
        )
        .await;
    let user = KeyIdentity::load_or_create(home.path().join("user.key"), None)?;
    let outsider = KeyIdentity::load_or_create(home.path().join("other.key"), None)?;
    let agent = gents_store::identity::resolve_agent_identity(runtime.as_ref(), &binding)?;
    let admin = signed_home.node_access();
    for did in [user.did(), outsider.did(), agent.did()] {
        for permission in [
            NodePermission::DocumentRead,
            NodePermission::DocumentUpdate,
            NodePermission::DacRelationAdd,
            NodePermission::DacRelationDelete,
            NodePermission::CollectionGet,
        ] {
            admin
                .grant_node_permission(&did.parse()?, permission)
                .await?;
        }
    }
    let owner = &signed_home.user;
    let owner_access = &signed_home.user_access;
    let user_access = signed_home.store.client_access(&user);
    let outsider_access = signed_home.store.client_access(&outsider);
    let agent_rows = owner_access.execute("{ Agent { _docID } }").await?;
    let agent_doc = agent_rows["data"]["Agent"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    owner_access
        .add_actor_relationship("Agent", &agent_doc, "session_writer", &user.did().parse()?)
        .await?;
    let owner_create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "mailbox-owner-seed",
        RequestScope::new(
            runtime.did(),
            owner.did(),
            agent.did(),
            "mailbox-delegated-session",
        ),
        "Seed",
        "interactive",
        "2026-11-04T00:00:00Z",
        AgentRequestAdmissionRecord::client(owner.did()),
    );
    let (session_doc, selected_agent_doc) =
        reserve_client_targets(owner_access, &owner_create).await?;
    // The delegate signs the request, so the claim requires its update on the
    // session, as the modeled cross-actor claim does of the immediate signer.
    owner_access
        .add_actor_relationship(
            "AgentSession",
            &session_doc,
            "working_agent",
            &user.did().parse()?,
        )
        .await?;
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "mailbox-delegated-request",
        RequestScope::new(
            runtime.did(),
            owner.did(),
            agent.did(),
            "mailbox-delegated-session",
        ),
        "File a notice",
        "interactive",
        "2026-11-04T00:00:00Z",
        AgentRequestAdmissionRecord::client(user.did()),
    );
    assert_eq!(selected_agent_doc, agent_doc);
    create.session_doc_id = Some(session_doc);
    create.agent_doc_id = Some(selected_agent_doc);
    crate::request::admission::sign_agent_request_create(&user, &mut create).await?;
    submit_client_request(&user_access, &create).await?;
    let request_doc = user_access
        .execute(
            r#"{ AgentRequest(filter: {request_id: {_eq: "mailbox-delegated-request"}}) { _docID } }"#,
        )
        .await?["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let claimed =
        crate::test_support::ClaimedRequest::existing(&signed_home, &binding, &request_doc)
            .drive(crate::test_support::Stage::Admitted)
            .await;
    let (mut lifecycle, agent_access) = (claimed.lifecycle, claimed.agent_access);
    let mut before_claim = Some(lifecycle.claimed_tool_context().is_ok());
    assert_eq!(
        lifecycle.claim_with_identity().await?,
        ClaimOutcome::Claimed
    );
    let context = lifecycle.claimed_tool_context()?;
    let mut after_claim = Some(context.admitted_client.is_some());
    gents_lean_vocab::snapshot().await;
    for case in gents_lean_vocab::families::mailbox_access_claim_tool_context::cases() {
        case.check(
            match case.input.committed {
                false => before_claim.take(),
                true => after_claim.take(),
            }
            .expect("one tool context observation per modeled claim step"),
        );
    }
    assert_eq!(
        context.admitted_client.as_ref().unwrap().signer_did,
        user.did()
    );
    assert_ne!(owner.did(), user.did());
    owner_access
        .delete_actor_relationship("Agent", &agent_doc, "session_writer", &user.did().parse()?)
        .await?;
    let tools: Arc<Vec<Box<dyn ToolDyn>>> = Arc::new(vec![Box::new(
        MailboxTool::new(
            node.clone(),
            MailboxNotificationPolicy {
                kind: MailboxKind::Ask,
                action: MailboxAction::StartRequest,
                ..Default::default()
            },
        )
        .with_access(agent_access.clone()),
    )]);
    let tools = bind_request_tools(tools, context);
    let args =
        serde_json::json!({"argv":["file"],"options":{"title":"delegated notice"}}).to_string();
    let receipt = tools[0]
        .call_with_receipt(args.clone(), &gents_loop::tool::ToolCallEnvelope::default())
        .await
        .result?;
    let receipt: serde_json::Value = serde_json::from_str(&receipt)?;
    assert_eq!(
        receipt["outcome"],
        serde_json::to_value(MailboxWriteOutcome::Created)?
    );
    assert_eq!(receipt["item"]["requester_did"], user.did());
    assert_eq!(receipt["item"]["request_id"], "mailbox-delegated-request");
    let doc = receipt["item"]["_docID"].as_str().unwrap();
    let query = format!("{{ MailboxItem(filter: {{_docID: {{_eq: \"{}\"}}}}) {{ _docID _version {{ cid height fieldName }} }} }}", gents_store::graphql::escape_graphql_string(doc));
    let rows = agent_access.execute(&query).await?;
    let version = gents_store::graphql::document_composite_version(
        &rows["data"]["MailboxItem"][0],
        "mailbox item",
    )?
    .unwrap();
    assert_block_signer(&node, &version.cid, agent.did()).await;
    let tool_visible = |access: &ConfigAccess| {
        let (access, query) = (access.clone(), query.clone());
        async move {
            Ok::<_, anyhow::Error>(
                !access.execute(&query).await?["data"]["MailboxItem"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
            )
        }
    };
    let mut tool_user = Some(tool_visible(&user_access).await?);
    let mut tool_other = Some(tool_visible(&outsider_access).await?);
    assert!(crate::operations::mailbox::dismiss(&outsider_access, doc)
        .await
        .is_err());
    agent_access
        .delete_actor_relationship("MailboxItem", doc, "recipient", &user.did().parse()?)
        .await?;
    let reused: serde_json::Value = serde_json::from_str(
        &tools[0]
            .call_with_receipt(args, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .result?,
    )?;
    assert_eq!(
        reused["outcome"],
        serde_json::to_value(MailboxWriteOutcome::Reused)?
    );
    assert_eq!(reused["item"]["_docID"], doc);
    assert!(user_access.execute(&query).await?["data"]["MailboxItem"]
        .as_array()
        .unwrap()
        .is_empty());
    agent_access
        .add_actor_relationship("MailboxItem", doc, "recipient", &user.did().parse()?)
        .await?;
    let stream = crate::request::streaming::DefraStreamWriter::new_for_lifecycle(
        node.clone(),
        &lifecycle,
        std::time::Duration::ZERO,
    )?;
    lifecycle.begin_owned_execution(&stream).await?;
    assert_eq!(
        lifecycle
            .terminalize_owned(
                RequestTerminalOutcome::Completed,
                gents_protocol::output::TerminalOutput::NoMessage,
                None
            )
            .await?,
        TerminalizeResult::Won
    );
    for case in gents_lean_vocab::families::mailbox_access_claim_visibility::cases() {
        case.check(
            match (case.input.item.as_str(), case.input.actor.as_str()) {
                ("tool", "user") => tool_user.take(),
                ("tool", "other") => tool_other.take(),
                _ => None,
            }
            .unwrap_or_else(|| panic!("no served observation for {:?}", case.input)),
        );
    }
    owner_access
        .add_actor_relationship("Agent", &agent_doc, "session_writer", &user.did().parse()?)
        .await?;
    let mut reply = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "mailbox-delegated-reply",
        RequestScope::new(
            runtime.did(),
            owner.did(),
            agent.did(),
            "mailbox-delegated-session",
        ),
        "Approved",
        "interactive",
        "2026-11-04T00:00:00Z",
        AgentRequestAdmissionRecord::client(user.did()),
    );
    reply.session_doc_id = create.session_doc_id.clone();
    reply.agent_doc_id = create.agent_doc_id.clone();
    reply.caused_by_source_doc_id = Some(doc.to_owned());
    crate::request::admission::sign_agent_request_create(&user, &mut reply).await?;
    submit_client_request(&user_access, &reply).await?;
    let reply_doc = agent_access
        .execute(
            r#"{ AgentRequest(filter: {request_id: {_eq: "mailbox-delegated-reply"}}) { _docID } }"#,
        )
        .await?["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut reply_lifecycle =
        crate::test_support::ClaimedRequest::existing(&signed_home, &binding, &reply_doc)
            .drive(crate::test_support::Stage::Admitted)
            .await
            .lifecycle;
    agent_access
        .delete_actor_relationship("MailboxItem", doc, "recipient", &user.did().parse()?)
        .await?;
    assert!(reply_lifecycle.claim_with_identity().await.is_err());
    assert_eq!(
        crate::operations::mailbox::get(&agent_access, doc)
            .await?
            .status,
        "open"
    );
    agent_access
        .add_actor_relationship("MailboxItem", doc, "recipient", &user.did().parse()?)
        .await?;
    assert_eq!(
        reply_lifecycle.claim_with_identity().await?,
        ClaimOutcome::Claimed
    );
    assert_eq!(
        crate::operations::mailbox::get(&agent_access, doc)
            .await?
            .status,
        "acted"
    );
    agent_access
        .delete_actor_relationship("MailboxItem", doc, "recipient", &user.did().parse()?)
        .await?;
    let claimed_reply = reply_lifecycle.request().clone();
    agent_access
        .transact_write("test.mailbox.reply_replay", |txn| {
            let claimed_reply = &claimed_reply;
            Box::pin(async move {
                crate::session::mailbox::claim_reply_in_txn(
                    txn,
                    claimed_reply,
                    &chrono::Utc::now().to_rfc3339(),
                )
                .await
            })
        })
        .await?;
    // A turn that continues the claimed request (a background-completion
    // wake) holds no client claim of its own and files for the signer of its
    // lineage's root.
    let signer = agent_access
        .managed_agent_signer()
        .expect("the working Agent signs its continuations");
    let continuation =
        crate::request::lifecycle::queue::mutation::build_session_request_at_hop_with_signer(
            lifecycle.request(),
            lifecycle.request().request_hop,
            crate::request::lifecycle::queue::mutation::SessionRequestFields {
                agent_did: agent.did(),
                content: gents_protocol::background_completion::BACKGROUND_COMPLETION_WAKE_PROMPT,
                execution_origin: ExecutionOrigin::Scheduled,
                input: lifecycle.request().input.continuation(
                    crate::request::lifecycle::queue::RequestQueue {
                        delivery: Default::default(),
                        position: None,
                        source: crate::request::lifecycle::queue::QueueSource::BackgroundCompletion,
                        policy: crate::request::lifecycle::queue::QueuePolicy::Coalesce,
                        key: Some(
                            crate::request::lifecycle::queue::QueueSource::BackgroundCompletion
                                .queue_key("mailbox-delegated-session"),
                        ),
                        queued_after_request_id: Some(lifecycle.request().request_id.clone()),
                        interrupted_request_id: None,
                        background_completion_wake_version: None,
                    },
                    None,
                    &lifecycle.request().doc_id,
                ),
                request_id: "mailbox-delegated-continuation",
                created_at: "2026-11-04T00:00:01Z",
                retry_key: None,
            },
            Some(&signer),
        )
        .await?;
    let continuation_doc = agent_access
        .transact_write("test.mailbox_continuation", |txn| {
            let continuation = &continuation;
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    crate::request::lifecycle::runtime_publication::publish(txn, continuation)
                        .await?,
                )
            })
        })
        .await?;
    let continued = bind_request_tools(
        Arc::new(vec![Box::new(
            MailboxTool::new(
                node.clone(),
                MailboxNotificationPolicy {
                    kind: MailboxKind::Ask,
                    action: MailboxAction::StartRequest,
                    ..Default::default()
                },
            )
            .with_access(agent_access.clone()),
        ) as Box<dyn ToolDyn>]),
        gents_loop::tool::ToolRequestContext {
            request_id: "mailbox-delegated-continuation".into(),
            request_doc_id: continuation_doc,
            node_did: runtime.did().to_owned(),
            agent_did: agent.did().to_owned(),
            session_id: "mailbox-delegated-session".into(),
            caused_by_source_doc_id: None,
            admitted_client: None,
        },
    );
    let continued: serde_json::Value = serde_json::from_str(
        &continued[0]
            .call_with_receipt(
                serde_json::json!({"argv":["file"],"options":{"title":"continued notice"}})
                    .to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .result?,
    )?;
    assert_eq!(continued["item"]["requester_did"], user.did());
    assert_eq!(
        continued["item"]["request_id"],
        "mailbox-delegated-continuation"
    );
    node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn session_repliers_can_answer_and_non_repliers_are_refused() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let signed_home = gents_documents::test_support::SignedHome::start(
        "mailbox-session-repliers",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&signed_home).await;
    let node = signed_home.store.node.clone();
    let runtime = signed_home.store.node_identity.clone();
    let owner = &signed_home.user;
    let owner_access = &signed_home.user_access;
    let owner_local = delegated_local_access(&signed_home, owner).await;
    let agent = gents_store::identity::resolve_agent_identity(runtime.as_ref(), &binding)?;
    let agent_access = signed_home.agent_access(&binding);
    let replier = KeyIdentity::load_or_create(directory.path().join("replier.key"), None)?;
    let non_replier = KeyIdentity::load_or_create(directory.path().join("non-replier.key"), None)?;
    for identity in [&replier, &non_replier] {
        grant_operator_user(&node, runtime.as_ref(), identity).await;
    }
    let replier_access = signed_home.store.client_access(&replier);
    let non_replier_access = signed_home.store.client_access(&non_replier);
    let session_id = "mailbox-session-replier";
    let seed = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "mailbox-session-replier-seed",
        RequestScope::new(runtime.did(), owner.did(), agent.did(), session_id),
        "Seed",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(owner.did()),
    );
    let (session_doc, agent_doc) = reserve_client_targets(owner_access, &seed)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let context = MailboxStampContext {
        requester_did: owner.did().to_owned(),
        node_did: runtime.did().to_owned(),
        agent_did: agent.did().to_owned(),
        session_id: Some(session_id.to_owned()),
    };
    let file_item = |source_id: &str| FileMailboxItemArgs {
        kind: MailboxKind::Ask,
        action: MailboxAction::StartRequest,
        title: "Approve delivery".into(),
        summary: Some("Shared-session question".into()),
        payload: None,
        source_kind: MailboxSourceKind::Session,
        source_id: source_id.into(),
        session_id: None,
        request_id: None,
        cause_doc_id: None,
        expected_collection: None,
        parent_item_id: None,
        deadline_at: None,
        answer_scope: MailboxAnswerScope::SessionRepliers,
    };
    let mut filing = file_item("condition-scope");
    filing.answer_scope = MailboxAnswerScope::RequesterOnly;
    let filed = crate::session::mailbox::stamp_condition_with_access(
        &node,
        &agent_access,
        &context,
        filing.clone(),
        "condition-scope",
    )
    .await?;
    filing.answer_scope = MailboxAnswerScope::SessionRepliers;
    assert!(crate::session::mailbox::stamp_condition_with_access(
        &node,
        &agent_access,
        &context,
        filing,
        "condition-scope",
    )
    .await
    .is_err());
    let stored = crate::operations::mailbox::get(&agent_access, &filed.item.doc_id).await?;
    assert_eq!(
        stored.parsed_answer_scope(),
        MailboxAnswerScope::RequesterOnly
    );

    let item_before_grant = stamp_create_with_access(
        &node,
        &agent_access,
        &context,
        file_item("before-grant-question"),
        MAILBOX_CLOSE_COLLECTIONS,
    )
    .await?;
    assert_eq!(
        item_before_grant.parsed_answer_scope(),
        MailboxAnswerScope::SessionRepliers
    );
    assert!(
        crate::operations::mailbox::get(&replier_access, &item_before_grant.doc_id)
            .await
            .is_err()
    );
    let access_input =
        |subject_did: &str, role| gents_protocol::operations::session::SessionAccessInput {
            session: gents_protocol::operations::session::SessionRef {
                node_did: runtime.did().to_owned(),
                session_id: session_id.to_owned(),
                requester_did: Some(owner.did().to_owned()),
            },
            subject_did: subject_did.to_owned(),
            role,
        };
    let receipt = crate::operations::session_access::grant(
        &owner_local,
        &access_input(
            replier.did(),
            gents_protocol::operations::session::SessionAccessRole::Replier,
        ),
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    assert!(receipt.keeps_read);
    assert!(receipt.keeps_reply);
    for identity in [&replier, &non_replier] {
        owner_access
            .add_actor_relationship(
                "Agent",
                &agent_doc,
                "administrator",
                &identity.did().parse()?,
            )
            .await?;
    }
    assert!(
        crate::operations::mailbox::get(&replier_access, &item_before_grant.doc_id)
            .await
            .is_ok()
    );
    assert!(
        crate::operations::mailbox::get(&non_replier_access, &item_before_grant.doc_id)
            .await
            .is_err()
    );
    let replier_context = MailboxStampContext {
        requester_did: non_replier.did().to_owned(),
        ..context.clone()
    };
    let replier_item = stamp_create_with_access(
        &node,
        &agent_access,
        &replier_context,
        file_item("replier-filed-question"),
        MAILBOX_CLOSE_COLLECTIONS,
    )
    .await?;
    assert!(
        crate::operations::mailbox::get(&replier_access, &replier_item.doc_id)
            .await
            .is_ok()
    );

    let item = stamp_create_with_access(
        &node,
        &agent_access,
        &context,
        file_item("answerable-question"),
        MAILBOX_CLOSE_COLLECTIONS,
    )
    .await?;
    let target = ReplyTarget {
        context: &context,
        session_doc: &session_doc,
        agent_doc: &agent_doc,
    };
    let mut accepted = submit_mailbox_reply(
        &signed_home,
        &binding,
        &replier,
        &replier_access,
        &target,
        &item,
        "mailbox-session-replier-answer",
    )
    .await?;
    assert_eq!(
        accepted.lifecycle.claim_with_identity().await?,
        ClaimOutcome::Claimed
    );
    let stream = crate::request::streaming::DefraStreamWriter::new_for_lifecycle(
        node.clone(),
        &accepted.lifecycle,
        std::time::Duration::ZERO,
    )?;
    accepted.lifecycle.begin_owned_execution(&stream).await?;
    assert_eq!(
        accepted
            .lifecycle
            .terminalize_owned(
                RequestTerminalOutcome::Completed,
                gents_protocol::output::TerminalOutput::NoMessage,
                None
            )
            .await?,
        TerminalizeResult::Won
    );
    let answered = crate::operations::mailbox::get(&agent_access, &item.doc_id).await?;
    assert_eq!(answered.status, "acted");
    assert_eq!(answered.responded_by.as_deref(), Some(replier.did()));
    assert_eq!(
        answered.resolved_doc_id.as_deref(),
        Some(accepted.doc_id.as_str())
    );

    let refused_item = stamp_create_with_access(
        &node,
        &agent_access,
        &context,
        file_item("refused-question"),
        MAILBOX_CLOSE_COLLECTIONS,
    )
    .await?;
    let mut refused = submit_mailbox_reply(
        &signed_home,
        &binding,
        &non_replier,
        &non_replier_access,
        &target,
        &refused_item,
        "mailbox-session-non-replier-answer",
    )
    .await?;
    let error = refused.lifecycle.claim_with_identity().await.unwrap_err();
    assert!(
        format!("{error:#}").contains("not permitted to answer"),
        "unexpected refusal: {error:#}"
    );
    refused
        .lifecycle
        .reject_admission("mailbox reply rejected")
        .await?;
    let unchanged = crate::operations::mailbox::get(&agent_access, &refused_item.doc_id).await?;
    assert_eq!(unchanged.status, "open");
    assert!(unchanged.responded_by.is_none());
    assert!(unchanged.resolved_doc_id.is_none());

    let revoked = crate::operations::session_access::revoke(
        &owner_local,
        &access_input(
            replier.did(),
            gents_protocol::operations::session::SessionAccessRole::Replier,
        ),
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    assert!(!revoked.kept_read);
    assert!(!revoked.kept_reply);
    assert!(
        crate::operations::mailbox::get(&replier_access, &refused_item.doc_id)
            .await
            .is_err()
    );
    assert!(
        crate::operations::mailbox::get(&replier_access, &replier_item.doc_id)
            .await
            .is_err()
    );
    let mut revoked_reply = submit_mailbox_reply(
        &signed_home,
        &binding,
        &replier,
        &replier_access,
        &target,
        &refused_item,
        "mailbox-session-revoked-answer",
    )
    .await?;
    let revoked_error = revoked_reply
        .lifecycle
        .claim_with_identity()
        .await
        .unwrap_err();
    assert!(
        format!("{revoked_error:#}").contains("not permitted to answer"),
        "unexpected refusal: {revoked_error:#}"
    );
    revoked_reply
        .lifecycle
        .reject_admission("mailbox reply rejected")
        .await?;

    let regranted = crate::operations::session_access::grant(
        &owner_local,
        &access_input(
            replier.did(),
            gents_protocol::operations::session::SessionAccessRole::Replier,
        ),
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    assert!(regranted.keeps_read);
    assert!(regranted.keeps_reply);
    assert!(
        crate::operations::mailbox::get(&replier_access, &refused_item.doc_id)
            .await
            .is_ok()
    );
    assert!(
        crate::operations::mailbox::get(&replier_access, &replier_item.doc_id)
            .await
            .is_ok()
    );
    let mut regranted_reply = submit_mailbox_reply(
        &signed_home,
        &binding,
        &replier,
        &replier_access,
        &target,
        &refused_item,
        "mailbox-session-regranted-answer",
    )
    .await?;
    assert_eq!(
        regranted_reply.lifecycle.claim_with_identity().await?,
        ClaimOutcome::Claimed
    );
    let answered = crate::operations::mailbox::get(&agent_access, &refused_item.doc_id).await?;
    assert_eq!(answered.status, "acted");
    assert_eq!(answered.responded_by.as_deref(), Some(replier.did()));

    node.shutdown().await?;
    Ok(())
}
