use super::*;
use gents_protocol::request_admission::{AgentRequestCreate, RequestScope};
use gents_protocol::row::AgentRequest;
use gents_session::request::admission::AgentRequestAdmissionVerifier;
use gents_session::request::lifecycle::{ClaimOutcome, ExecutionOrigin, RequestLifecycle};
use gents_session::test_support::{seed_owned_agent, serve_client_node};
use gents_store::config_client::{ConfigAccess, NodePermission};
use gents_store::test_support::grant_operator_user;

#[tokio::test]
async fn watcher_routes_native_private_requests_as_their_selected_agents() {
    use gents_session::request::watcher::{DefraWatcher, Watcher};
    let home = tempfile::tempdir().unwrap();
    let user = KeyIdentity::load_or_create(home.path().join("user.key"), None).unwrap();
    let (db, runtime) = serve_client_node(
        "watcher-routes-native-private-requests-a",
        gents_automation::lifecycle_hooks::composition(),
    )
    .await;
    let runtime: Arc<dyn NodeIdentity> = Arc::new(runtime);
    let node = db.node.clone();
    grant_operator_user(&node, runtime.as_ref(), &user).await;
    let first = gents_store::identity::provision_agent_identity(runtime.as_ref()).unwrap();
    let second = gents_store::identity::provision_agent_identity(runtime.as_ref()).unwrap();
    let first_signer =
        gents_store::identity::resolve_agent_identity(runtime.as_ref(), &first).unwrap();
    let second_signer =
        gents_store::identity::resolve_agent_identity(runtime.as_ref(), &second).unwrap();
    let owner = db.client_access(&user);
    seed_owned_agent(&owner, runtime.did(), &first).await;
    let parent = owner.execute("{ Node { _docID } }").await.unwrap()["data"]["Node"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let agent_doc = create_client_agent(&owner, runtime.did(), &second).await;
    owner
        .add_resource_relationship("Agent", &agent_doc, "parent", "nodes", &parent)
        .await
        .unwrap();
    owner
        .add_actor_relationship(
            "Agent",
            &agent_doc,
            "executor",
            &second.agent_did.parse().unwrap(),
        )
        .await
        .unwrap();
    for (binding, request_id, session_id) in [
        (&second, "z-first", "second-session"),
        (&first, "a-second", "first-session"),
    ] {
        let request = gents_session::request::lifecycle::build_signed_client_request(
            &owner,
            gents_session::request::lifecycle::RequestSpec::new(
                RequestPurpose::Normal,
                gents_session::request::lifecycle::RequestIdentity {
                    request_id: request_id.into(),
                    node_did: runtime.did().into(),
                    requester_did: Some(user.did().into()),
                    agent_did: binding.agent_did.clone(),
                    session_id: session_id.into(),
                    content: "work".into(),
                    execution_origin: ExecutionOrigin::Interactive,
                    created_at: "2026-11-04T00:00:00Z".into(),
                },
                AgentRequestAdmissionRecord::client(user.did()),
            ),
            gents_session::request::lifecycle::RequestSigner::Identity(&user),
        )
        .await
        .unwrap();
        submit_client_request(&owner, &request).await.unwrap();
    }
    // The runtime DID cannot read user-owned sessions. Resuming completion must
    // use the selected agent for both session validation and sequence recovery.
    let agent_access = ConfigAccess::local_managed_agent(
        node.clone(),
        first.agent_did.parse().unwrap(),
        first_signer.as_ref(),
    )
    .unwrap();
    let sessions = agent_access
        .execute("{ AgentSession { _docID session_id } }")
        .await
        .unwrap();
    let session_doc = sessions["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session_id"] == "first-session")
        .unwrap()["_docID"]
        .as_str()
        .unwrap();
    let created_message = agent_access.write("test.resume.message", &format!(
        r#"mutation {{ create_AgentMessage(input: {{node_did: "{}", requester_did: "{}", session_id: "first-session", sequence: 9}}) {{ _docID }} }}"#,
        runtime.did(), user.did())).await.unwrap();
    let message_doc =
        gents_store::graphql::created_doc_id(&created_message, "AgentMessage").unwrap();
    gents_store::test_support::relationships::resource_in_txn(
        &agent_access,
        "AgentMessage",
        &message_doc,
        "parent",
        "sessions",
        session_doc,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        gents_session::session::max_sequence_as(
            &node,
            "first-session",
            runtime.did(),
            Some(user.did()),
            Some(first.agent_did.parse().unwrap())
        )
        .await
        .unwrap(),
        9
    );
    let hook = gents_toolcalls::call::hook::DefraSessionHook::resume_with_actor_policy(
        node.clone(),
        "first-session",
        runtime.did(),
        Some(user.did()),
        first.agent_did.parse().unwrap(),
        gents_toolcalls::call::hook::FailurePolicy::default(),
    )
    .await
    .unwrap();
    assert_eq!(hook.session_id().await.as_deref(), Some("first-session"));
    let runtime_resume = gents_toolcalls::call::hook::DefraSessionHook::resume_with_actor_policy(
        node.clone(),
        "first-session",
        runtime.did(),
        Some(user.did()),
        runtime.did().parse().unwrap(),
        gents_toolcalls::call::hook::FailurePolicy::default(),
    )
    .await
    .err()
    .expect("the hosting runtime node key must never resume a private session");
    assert!(
        gents_store::config_client::is_runtime_actor_authority_error(runtime_resume.as_ref()),
        "expected RuntimeActorAuthorityError, got {runtime_resume:#}"
    );
    let reader = gents_store::test_support::unrelated_document_reader(&node).await;
    let reader_did = reader.actor_did().unwrap();
    for actor in [reader_did.as_str(), second.agent_did.as_str()] {
        assert!(
            gents_toolcalls::call::hook::DefraSessionHook::resume_with_actor_policy(
                node.clone(),
                "first-session",
                runtime.did(),
                Some(user.did()),
                actor.parse().unwrap(),
                gents_toolcalls::call::hook::FailurePolicy::default(),
            )
            .await
            .is_err(),
            "an unrelated actor cannot resume a private session"
        );
    }
    let root_rows = reader
        .execute("{ AgentRequest { request_id } }")
        .await
        .unwrap();
    assert_eq!(
        root_rows["data"]["AgentRequest"],
        serde_json::json!([]),
        "unrelated reader does not inherit private requests"
    );
    let first_rows = ConfigAccess::local_as(node.clone(), first.agent_did.parse().unwrap())
        .execute("{ AgentRequest { request_id } }")
        .await
        .unwrap();
    assert_eq!(
        first_rows["data"]["AgentRequest"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        first_rows["data"]["AgentRequest"][0]["request_id"],
        "a-second"
    );
    let mut watcher = DefraWatcher::for_agents(
        node.clone(),
        runtime.did(),
        vec![first_signer.clone(), second_signer.clone()],
    )
    .unwrap();
    for request_id in ["z-first", "a-second"] {
        assert_eq!(
            watcher.next_request().await.unwrap().unwrap().request_id,
            request_id
        );
    }
    let mut session_reads: Vec<(&str, bool)> = Vec::new();
    for (binding, signer, other, session_id) in [
        (&first, &first_signer, &second, "first-autonomous-session"),
        (&second, &second_signer, &first, "second-autonomous-session"),
    ] {
        let access = ConfigAccess::local_managed_agent(
            node.clone(),
            binding.agent_did.parse().unwrap(),
            signer.as_ref(),
        )
        .unwrap();
        let mut request = AgentRequestCreate::base(
            RequestPurpose::Normal,
            format!("{session_id}-request"),
            RequestScope::new(
                runtime.did(),
                &binding.agent_did,
                &binding.agent_did,
                session_id,
            ),
            "autonomous work",
            "interactive",
            "2026-11-04T00:00:00Z",
            AgentRequestAdmissionRecord::local_self(&binding.agent_did),
        );
        gents_session::request::admission::sign_agent_request_create(signer.as_ref(), &mut request)
            .await
            .unwrap();
        reserve_goal_session(&access, &request).await.unwrap();
        let query = format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ session_id }} }}"#,
            gents_store::graphql::escape_graphql_string(session_id),
        );
        let sibling = ConfigAccess::local_as(node.clone(), other.agent_did.parse().unwrap());
        for (observer, role) in [(&access, "agent"), (&owner, "user"), (&sibling, "sibling")] {
            let rows = observer.execute(&query).await.unwrap();
            session_reads.push((
                role,
                !rows["data"]["AgentSession"].as_array().unwrap().is_empty(),
            ));
        }
    }
    for case in gents_lean_vocab::families::household_automated_session_read::cases() {
        let reads: Vec<bool> = session_reads
            .iter()
            .filter(|(role, _)| *role == case.input.role)
            .map(|(_, visible)| *visible)
            .collect();
        assert!(
            reads.len() == 2 && reads[0] == reads[1],
            "both autonomous sessions observe {:?}: {reads:?}",
            case.input
        );
        case.check(Some(reads[0]));
    }
    watcher
        .set_agent_identities(vec![first_signer.clone()])
        .unwrap();
    let remaining = watcher.pending_requests().await.unwrap();
    assert!(remaining
        .iter()
        .all(|request| request.agent_did == first.agent_did));
    watcher
        .set_agent_identities(vec![first_signer.clone(), second_signer.clone()])
        .unwrap();
    async fn set_agent_enabled(owner: &ConfigAccess, agent_doc: &str, enabled: bool) {
        owner
            .transact_write("test.watcher.set_agent_enabled", |txn| {
                Box::pin(async move {
                    txn.execute_client_signed_update(
                        &format!(
                            r#"mutation($input: AgentMutationInputArg!) {{ update_Agent(docID: "{}", input: $input) {{ _docID }} }}"#,
                            gents_store::graphql::escape_graphql_string(agent_doc)
                        ),
                        &serde_json::json!({"input": {"enabled": enabled}}),
                        gents_protocol::schemas::AGENT,
                    )
                    .await
                })
            })
            .await
            .unwrap();
    }
    set_agent_enabled(&owner, &agent_doc, false).await;
    let partial = watcher.scan_pending_requests().await.unwrap();
    assert_eq!(
        partial
            .requests
            .iter()
            .map(|request| request.agent_did.as_str())
            .collect::<Vec<_>>(),
        [first.agent_did.as_str()]
    );
    assert_eq!(
        partial
            .failures
            .iter()
            .map(|failure| failure.actor())
            .collect::<Vec<_>>(),
        [second.agent_did.as_str()]
    );
    assert!(partial.needs_rescan());
    watcher
        .set_agent_identities(vec![second_signer.clone()])
        .unwrap();
    let error = watcher
        .pending_requests()
        .await
        .expect_err("missing NAC root is not an empty queue");
    assert!(
        error.to_string().contains(&second.agent_did),
        "the failed actor is reported: {error:#}"
    );
    set_agent_enabled(&owner, &agent_doc, true).await;
    watcher
        .set_agent_identities(vec![first_signer.clone(), second_signer])
        .unwrap();
    let restored = watcher.scan_pending_requests().await.unwrap();
    assert!(restored.failures.is_empty(), "{:?}", restored.failures);
    assert!(!restored.needs_rescan());
    for agent in [&first.agent_did, &second.agent_did] {
        assert!(
            restored
                .requests
                .iter()
                .any(|request| &request.agent_did == agent),
            "{agent} work is scanned once its access returns"
        );
    }
    node.shutdown().await.unwrap();
}

#[tokio::test]
async fn client_tool_control_claim_rechecks_native_authority_and_retains_committed_claim() {
    use gents_protocol::tool_call::AwaitMode;
    use gents_toolcalls::call::control::client::{
        claim, claim_paused, claim_unavailable, execute_claimed, prepare, read_receipt,
        recover_claim, submit, ClaimPause,
    };
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        publish_accepted_on_claimed_request, AcceptedFixtureCall,
    };

    let grant_cases = gents_lean_vocab::families::native_refinement_grant_scenario::cases();
    let mut publications = Vec::new();
    let claim_cases = gents_lean_vocab::families::native_refinement_claim_scenario::cases();
    type ClaimKey = (
        &'static str,
        Option<&'static str>,
        &'static str,
        &'static str,
        bool,
        bool,
        bool,
        u64,
    );
    let held = |read, update, invoke| -> ClaimKey {
        (
            "agent",
            Some("client"),
            "call",
            "doc",
            read,
            update,
            invoke,
            0,
        )
    };
    let mut claims: Vec<(ClaimKey, bool)> = Vec::new();
    let home = tempfile::tempdir().unwrap();
    let user = KeyIdentity::load_or_create(home.path().join("user.key"), None).unwrap();
    let foreign =
        KeyIdentity::load_or_create(home.path().join("foreign-control.key"), None).unwrap();
    let collaborator =
        KeyIdentity::load_or_create(home.path().join("collaborator.key"), None).unwrap();
    let (db, runtime) = serve_client_node(
        "client-tool-control-claim-rechecks-nativ",
        gents_automation::lifecycle_hooks::composition(),
    )
    .await;
    let runtime: Arc<dyn NodeIdentity> = Arc::new(runtime);
    let node = db.node.clone();
    grant_operator_user(&node, runtime.as_ref(), &user).await;
    let binding = gents_store::identity::provision_agent_identity(runtime.as_ref()).unwrap();
    let second_binding = gents_store::identity::provision_agent_identity(runtime.as_ref()).unwrap();
    let admin = ConfigAccess::local_as(node.clone(), runtime.did().parse().unwrap());
    for did in [
        foreign.did(),
        collaborator.did(),
        binding.agent_did.as_str(),
        second_binding.agent_did.as_str(),
    ] {
        for permission in [
            NodePermission::CollectionGet,
            NodePermission::DocumentRead,
            NodePermission::DocumentUpdate,
            NodePermission::DacRelationAdd,
            NodePermission::DacRelationDelete,
        ] {
            admin
                .grant_node_permission(&did.parse().unwrap(), permission)
                .await
                .unwrap();
        }
    }
    let user_access = db.client_access(&user);
    seed_owned_agent(&user_access, runtime.did(), &binding).await;
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "tool-control-request",
        RequestScope::new(
            runtime.did(),
            user.did(),
            &binding.agent_did,
            "tool-control-session",
        ),
        "run",
        "interactive",
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        AgentRequestAdmissionRecord::client(user.did()),
    );
    create.session_doc_id = Some(reserve_goal_session(&user_access, &create).await.unwrap());
    let rows = user_access.execute("{ Agent { _docID } }").await.unwrap();
    create.agent_doc_id = Some(rows["data"]["Agent"][0]["_docID"].as_str().unwrap().into());
    let agent_doc = create.agent_doc_id.clone().unwrap();
    // The collaborator reads the Agent's sessions and their tool calls; the
    // phases below vary only its update and invoke authority.
    for relation in ["reader", "session_writer"] {
        user_access
            .add_actor_relationship(
                "Agent",
                &agent_doc,
                relation,
                &collaborator.did().parse().unwrap(),
            )
            .await
            .unwrap();
    }
    // `session_writer` confers invoke but not session update, which comes
    // from the session's `working_agent` or the Agent's `session_admin`
    // (`Identity.Household.policy`).
    user_access
        .add_actor_relationship(
            "AgentSession",
            create.session_doc_id.as_ref().unwrap(),
            "working_agent",
            &collaborator.did().parse().unwrap(),
        )
        .await
        .unwrap();
    gents_session::request::admission::sign_agent_request_create(&user, &mut create)
        .await
        .unwrap();
    submit_client_request(&user_access, &create).await.unwrap();
    let agent: identity::Did = binding.agent_did.parse().unwrap();
    let agent_identity =
        gents_store::identity::resolve_agent_identity(runtime.as_ref(), &binding).unwrap();
    let agent_access =
        ConfigAccess::local_managed_agent(node.clone(), agent.clone(), agent_identity.as_ref())
            .unwrap();
    let query = format!(
        "{{ AgentRequest {{ {} }} }}",
        gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
    );
    let response = agent_access.execute(&query).await.unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
    let request = AgentRequest::try_from(row).unwrap();
    let (_owner, authority) = gents_p2p::p2p_reconcile::enrollment_authority_channel();
    let verifier = AgentRequestAdmissionVerifier::new(node.clone(), runtime.clone(), authority);
    let (request, admission) = verifier
        .verify_fresh_for_claim(&request, &binding.agent_did)
        .await
        .unwrap();
    let mut lifecycle = RequestLifecycle::new_with_execution_binding(
        node.clone(),
        request,
        60,
        ExecutionOrigin::Interactive,
        String::new(),
    );
    lifecycle
        .bind_managed_agent(agent_identity.as_ref())
        .unwrap();
    lifecycle.set_client_claim_admission(admission);
    assert!(matches!(
        lifecycle.claim_with_identity().await,
        Ok(ClaimOutcome::Claimed)
    ));
    let tool = publish_accepted_on_claimed_request(
        node.clone(),
        &mut lifecycle,
        runtime.did(),
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "bash",
            tool_call_id: "control-call",
            arguments: serde_json::json!({"command":"work"}),
            await_mode: AwaitMode::Background,
            start_running: false,
        },
    )
    .await
    .unwrap();
    let tool_doc = tool.doc_id().unwrap();
    agent_access.write("test.control.background_mode", &format!(r#"mutation {{ update_AgentToolCall(docID: "{}", input: {{ await_mode: "background" }}) {{ _docID }} }}"#, tool_doc)).await.unwrap();
    let collaborator_access = db.client_access(&collaborator);
    let collaborator_intent = prepare(
        &collaborator_access,
        &collaborator,
        runtime.did(),
        tool_doc,
        Some(("tool-control-session", "control-call")),
        "process_stop",
    )
    .await
    .unwrap();
    let document_race = submit(&collaborator_access, &collaborator_intent)
        .await
        .unwrap();
    let document_pause = Arc::new(ClaimPause {
        observed: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
        armed: std::sync::atomic::AtomicBool::new(true),
    });
    let document_claim = {
        let node = node.clone();
        let access = agent_access.clone();
        let agent = agent.clone();
        let doc = document_race.clone();
        let pause = document_pause.clone();
        tokio::spawn(async move { claim_paused(&node, &access, &agent, &doc, &pause).await })
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        document_pause.observed.notified(),
    )
    .await
    .expect("claim did not observe document ACP");
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        user_access.delete_actor_relationship(
            "Agent",
            &agent_doc,
            "session_writer",
            &collaborator.did().parse().unwrap(),
        ),
    )
    .await
    .expect("document ACP revocation did not finish")
    .unwrap();
    document_pause.resume.notify_one();
    claims.push((
        ("agent", Some("client"), "call", "doc", true, true, true, 1),
        document_claim.await.unwrap().unwrap().is_some(),
    ));
    let session_doc = create.session_doc_id.as_ref().unwrap();
    user_access
        .delete_actor_relationship(
            "AgentSession",
            session_doc,
            "working_agent",
            &collaborator.did().parse().unwrap(),
        )
        .await
        .unwrap();
    user_access
        .add_actor_relationship(
            "AgentSession",
            session_doc,
            "reader",
            &collaborator.did().parse().unwrap(),
        )
        .await
        .unwrap();
    user_access
        .add_actor_relationship(
            "Agent",
            &agent_doc,
            "executor",
            &collaborator.did().parse().unwrap(),
        )
        .await
        .unwrap();
    let denied_update = prepare(
        &collaborator_access,
        &collaborator,
        runtime.did(),
        tool_doc,
        Some(("tool-control-session", "control-call")),
        "process_stop",
    )
    .await
    .unwrap();
    let denied_update = submit(&collaborator_access, &denied_update).await.unwrap();
    claims.push((
        held(true, false, true),
        claim(&node, &agent_access, &agent, &denied_update)
            .await
            .unwrap()
            .is_some(),
    ));
    let denied_update_receipt = read_receipt(
        &collaborator_access,
        runtime.did(),
        &denied_update,
        tool_doc,
        "process_stop",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        denied_update_receipt.outcome,
        gents_protocol::process_control::ToolControlReceiptOutcome::Rejected
    ));
    user_access
        .delete_actor_relationship(
            "Agent",
            &agent_doc,
            "executor",
            &collaborator.did().parse().unwrap(),
        )
        .await
        .unwrap();
    user_access
        .add_actor_relationship(
            "AgentSession",
            session_doc,
            "working_agent",
            &collaborator.did().parse().unwrap(),
        )
        .await
        .unwrap();
    let denied_invoke = prepare(
        &collaborator_access,
        &collaborator,
        runtime.did(),
        tool_doc,
        Some(("tool-control-session", "control-call")),
        "process_stop",
    )
    .await
    .unwrap();
    let denied_invoke = submit(&collaborator_access, &denied_invoke).await.unwrap();
    claims.push((
        held(true, true, false),
        claim(&node, &agent_access, &agent, &denied_invoke)
            .await
            .unwrap()
            .is_some(),
    ));
    let denied_invoke_receipt = read_receipt(
        &collaborator_access,
        runtime.did(),
        &denied_invoke,
        tool_doc,
        "process_stop",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        denied_invoke_receipt.outcome,
        gents_protocol::process_control::ToolControlReceiptOutcome::Rejected
    ));
    user_access
        .add_actor_relationship(
            "Agent",
            &agent_doc,
            "session_writer",
            &collaborator.did().parse().unwrap(),
        )
        .await
        .unwrap();
    let denied_read = prepare(
        &collaborator_access,
        &collaborator,
        runtime.did(),
        tool_doc,
        Some(("tool-control-session", "control-call")),
        "process_stop",
    )
    .await
    .unwrap();
    let denied_read = submit(&collaborator_access, &denied_read).await.unwrap();
    admin
        .revoke_node_permission(
            &collaborator.did().parse().unwrap(),
            NodePermission::DocumentRead,
        )
        .await
        .unwrap();
    claims.push((
        held(false, true, true),
        claim(&node, &agent_access, &agent, &denied_read)
            .await
            .unwrap()
            .is_some(),
    ));
    assert!(matches!(
        prepare(
            &user_access,
            &user,
            runtime.did(),
            tool_doc,
            Some(("tool-control-session", "different-call")),
            "process_stop"
        )
        .await,
        Err(gents_toolcalls::call::control::client::ClientControlError::NotFound)
    ));
    let signed = prepare(
        &user_access,
        &user,
        runtime.did(),
        tool_doc,
        Some(("tool-control-session", "control-call")),
        "process_stop",
    )
    .await
    .unwrap();
    let mut tampered = signed.clone();
    tampered.action = "job_stop".into();
    assert!(matches!(
        submit(&user_access, &tampered).await,
        Err(gents_toolcalls::call::control::client::ClientControlError::NotAuthorized)
    ));
    assert!(matches!(
        submit(&collaborator_access, &signed).await,
        Err(gents_toolcalls::call::control::client::ClientControlError::NotAuthorized)
    ));
    fn intent_row(
        intent: &gents_protocol::process_control::ToolControlIntent,
    ) -> anyhow::Result<serde_json::Value> {
        Ok(serde_json::json!({"input": {
            "intent_id": intent.intent_id, "intent_json": serde_json::to_string(intent)?,
            "client_did": intent.client_did, "agent_did": intent.agent_did,
            "node_did": intent.node_did, "session_id": intent.session_id,
            "session_doc_id": intent.session_doc_id, "request_doc_id": intent.request_doc_id,
            "requester_did": intent.requester_did, "tool_call_id": intent.tool_call_id,
            "tool_call_doc_id": intent.tool_call_doc_id, "action": intent.action, "state": "pending"
        }}))
    }
    /// Writes `intent` as the native owner `access` names, the way a client
    /// stores its own intent, and lets `agent` read it.
    async fn persist_intent(
        access: &ConfigAccess,
        intent: &gents_protocol::process_control::ToolControlIntent,
        agent: &identity::Did,
    ) -> String {
        let doc = access.transact_write("test.control.persisted_intent", |txn| {
            Box::pin(async move {
                let response = txn.execute_client_signed_create(
                    "mutation($input: AgentToolControlMutationInputArg!) { create_AgentToolControl(input: $input) { _docID } }",
                    &intent_row(intent)?,
                    gents_protocol::schemas::AGENT_TOOL_CONTROL,
                ).await?;
                Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(&response, "AgentToolControl")?)
            })
        }).await.unwrap();
        access
            .add_actor_relationship("AgentToolControl", &doc, "working_agent", agent)
            .await
            .unwrap();
        doc
    }
    let persisted_tampered = persist_intent(&user_access, &tampered, &agent).await;
    assert!(
        claim(&node, &agent_access, &agent, &persisted_tampered)
            .await
            .unwrap()
            .is_none(),
        "the agent rejects a stored intent whose signed operation was changed"
    );
    async fn publish(
        access: &ConfigAccess,
        user: &KeyIdentity,
        node_did: &str,
        tool_doc: &str,
    ) -> String {
        let intent = prepare(
            access,
            user,
            node_did,
            tool_doc,
            Some(("tool-control-session", "control-call")),
            "process_stop",
        )
        .await
        .unwrap();
        submit(access, &intent).await.unwrap()
    }
    let first = publish(&user_access, &user, runtime.did(), tool_doc).await;
    let second = publish(&user_access, &user, runtime.did(), tool_doc).await;
    let third = publish(&user_access, &user, runtime.did(), tool_doc).await;
    let fourth = publish(&user_access, &user, runtime.did(), tool_doc).await;
    let fifth = publish(&user_access, &user, runtime.did(), tool_doc).await;
    let foreign_access = db.client_access(&foreign);
    let fake = foreign_access.transact_write("test.control.foreign_claim", |txn| {
        let first = &first; let binding = &binding;
        Box::pin(async move {
            let response = txn.execute_client_signed_create(
                "mutation($input: AgentToolControlClaimMutationInputArg!) { create_AgentToolControlClaim(input: $input) { _docID } }",
                &serde_json::json!({"input": {"intent_doc_id": first, "intent_json": "{}", "agent_did": binding.agent_did, "receipt_json": "{}", "settled": true}}),
                gents_protocol::schemas::AGENT_TOOL_CONTROL_CLAIM,
            ).await?;
            Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(&response, "AgentToolControlClaim")?)
        })
    }).await.unwrap();
    gents_store::test_support::relationships::actor_in_txn(
        &foreign_access,
        "AgentToolControlClaim",
        &fake,
        "working_agent",
        &agent,
        false,
    )
    .await
    .unwrap();
    gents_store::test_support::relationships::actor_in_txn(
        &foreign_access,
        "AgentToolControlClaim",
        &fake,
        "reader",
        &user.did().parse().unwrap(),
        false,
    )
    .await
    .unwrap();
    async fn resigned(
        user: &KeyIdentity,
        mut intent: gents_protocol::process_control::ToolControlIntent,
    ) -> gents_protocol::process_control::ToolControlIntent {
        intent.signature = user.sign(&intent.signing_payload().unwrap()).await.unwrap();
        intent
    }
    let held_intent = || {
        prepare(
            &user_access,
            &user,
            runtime.did(),
            tool_doc,
            Some(("tool-control-session", "control-call")),
            "process_stop",
        )
    };
    /// What the claim's checks before its native owner check observe of a
    /// stored intent, read as `access`: the one row it reads, the Agent that row
    /// names, and the native owners the claim transaction reports for it.
    async fn observed_intent(
        case: &str,
        access: &ConfigAccess,
        doc: &str,
    ) -> (String, Vec<Option<String>>) {
        let rows = access
            .execute(&format!(
                r#"{{ AgentToolControl(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ agent_did state }} }}"#
            ))
            .await
            .unwrap();
        let rows = rows["data"]["AgentToolControl"].as_array().unwrap().clone();
        let [row] = rows.as_slice() else {
            panic!("{case}: the claimant reads exactly one intent row: {rows:?}");
        };
        assert_eq!(row["state"], "pending");
        let owners = access
            .transact_readonly("test.control.intent_owner", |txn| {
                Box::pin(async move {
                    txn.document_owners("AgentToolControl", &[doc.to_owned()])
                        .await
                })
            })
            .await
            .unwrap();
        (
            row["agent_did"].as_str().unwrap().to_owned(),
            owners
                .into_iter()
                .map(|observed| observed.owner.map(|did| did.as_str().to_owned()))
                .collect(),
        )
    }
    let second_agent: identity::Did = second_binding.agent_did.parse().unwrap();
    let second_identity =
        gents_store::identity::resolve_agent_identity(runtime.as_ref(), &second_binding).unwrap();
    let second_access = ConfigAccess::local_managed_agent(
        node.clone(),
        second_agent.clone(),
        second_identity.as_ref(),
    )
    .unwrap();
    let other_claimant =
        persist_intent(&user_access, &held_intent().await.unwrap(), &second_agent).await;
    let (named, _) = observed_intent("other_claimant", &second_access, &other_claimant).await;
    assert_ne!(named, second_agent.as_str(), "the row names another Agent");
    claims.push((
        ("other", Some("client"), "call", "doc", true, true, true, 0),
        claim(&node, &second_access, &second_agent, &other_claimant)
            .await
            .unwrap()
            .is_some(),
    ));
    let unowned_intent = held_intent().await.unwrap();
    let unowned = ConfigAccess::local(node.clone())
        .transact_write("test.control.unowned_intent", |txn| {
            let unowned_intent = &unowned_intent;
            Box::pin(async move {
                let response = txn
                    .execute_with_variables(
                        "mutation($input: AgentToolControlMutationInputArg!) { create_AgentToolControl(input: $input) { _docID } }",
                        &intent_row(unowned_intent)?,
                    )
                    .await?;
                Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(
                    &response,
                    "AgentToolControl",
                )?)
            })
        })
        .await
        .expect("an intent row with no native owner");
    let intent_rows = |doc: &str| {
        format!(r#"{{ AgentToolControl(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ _docID }} }}"#)
    };
    let unowned_rows = ConfigAccess::local(node.clone())
        .execute(&intent_rows(&unowned))
        .await
        .unwrap();
    assert_eq!(
        unowned_rows["data"]["AgentToolControl"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    let unowned_rows = agent_access.execute(&intent_rows(&unowned)).await.unwrap();
    assert_eq!(
        unowned_rows["data"]["AgentToolControl"]
            .as_array()
            .map(Vec::len),
        Some(0),
        "the selected Agent reads no intent row that has no native owner, so the claim \
         refuses it before the owner check"
    );
    claims.push((
        ("agent", None, "call", "doc", true, true, true, 0),
        claim(&node, &agent_access, &agent, &unowned)
            .await
            .unwrap()
            .is_some(),
    ));
    let foreign_owned =
        persist_intent(&foreign_access, &held_intent().await.unwrap(), &agent).await;
    let (named, owners) = observed_intent("foreign_owned", &agent_access, &foreign_owned).await;
    assert_eq!(named, agent.as_str());
    assert_eq!(owners, [Some(foreign.did().to_owned())]);
    claims.push((
        ("agent", Some("other"), "call", "doc", true, true, true, 0),
        claim(&node, &agent_access, &agent, &foreign_owned)
            .await
            .unwrap()
            .is_some(),
    ));
    let mut other_call = held_intent().await.unwrap();
    other_call.tool_call_id = "other-call".into();
    let other_call = persist_intent(&user_access, &resigned(&user, other_call).await, &agent).await;
    let (named, owners) = observed_intent("other_call", &agent_access, &other_call).await;
    assert_eq!(named, agent.as_str());
    assert_eq!(owners, [Some(user.did().to_owned())]);
    claims.push((
        ("agent", Some("client"), "other", "doc", true, true, true, 0),
        claim(&node, &agent_access, &agent, &other_call)
            .await
            .unwrap()
            .is_some(),
    ));
    let mut other_doc = held_intent().await.unwrap();
    other_doc.tool_call_doc_id = session_doc.clone();
    let other_doc = persist_intent(&user_access, &resigned(&user, other_doc).await, &agent).await;
    let (named, owners) = observed_intent("other_doc", &agent_access, &other_doc).await;
    assert_eq!(named, agent.as_str());
    assert_eq!(owners, [Some(user.did().to_owned())]);
    claims.push((
        (
            "agent",
            Some("client"),
            "call",
            "other",
            true,
            true,
            true,
            0,
        ),
        claim(&node, &agent_access, &agent, &other_doc)
            .await
            .unwrap()
            .is_some(),
    ));
    let other = identity::Did::new(user.did()).unwrap();
    assert!(claim(&node, &agent_access, &other, &first).await.is_err());
    assert!(
        claim(&node, &ConfigAccess::local(node.clone()), &agent, &first)
            .await
            .is_err()
    );
    claims.push((
        held(true, true, true),
        claim(&node, &agent_access, &agent, &first)
            .await
            .unwrap()
            .is_some(),
    ));
    let claim_query = |intent: &str| {
        format!(
            r#"{{ AgentToolControlClaim(filter: {{ intent_doc_id: {{ _eq: "{}" }} }}) {{ _docID receipt_json }} }}"#,
            intent
        )
    };
    let first_rows = agent_access.execute(&claim_query(&first)).await.unwrap();
    let first_claim = first_rows["data"]["AgentToolControlClaim"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["_docID"].as_str())
        .find(|id| *id != fake)
        .unwrap()
        .to_owned();
    assert!(claim_unavailable(&node, &agent_access, &agent, &fourth)
        .await
        .unwrap()
        .is_none());
    let unavailable = read_receipt(
        &user_access,
        runtime.did(),
        &fourth,
        tool_doc,
        "process_stop",
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        unavailable.outcome,
        gents_protocol::process_control::ToolControlReceiptOutcome::Rejected
    ));
    let failed_claim = claim(&node, &agent_access, &agent, &third)
        .await
        .unwrap()
        .unwrap();
    let (result, mutation_count) =
        gents_store::config_client::ConfigApplyTxn::with_successful_mutation_failure_at(
            Some(1),
            execute_claimed(
                &node,
                &agent_access,
                &gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry::default(),
                &agent,
                failed_claim,
            ),
        )
        .await;
    result.unwrap();
    assert!(
        mutation_count > 1,
        "the agent stores the signed result after a failed control mutation"
    );
    let unconfirmed = read_receipt(
        &user_access,
        runtime.did(),
        &third,
        tool_doc,
        "process_stop",
    )
    .await
    .unwrap();
    publications.push((true, unconfirmed.is_some()));
    let unconfirmed = unconfirmed.unwrap();
    assert!(matches!(
        &unconfirmed.outcome,
        gents_protocol::process_control::ToolControlReceiptOutcome::Unconfirmed
    ));
    let mut forged = unconfirmed.clone();
    forged.outcome = gents_protocol::process_control::ToolControlReceiptOutcome::Process(
        gents_protocol::process_control::ProcessControlOutcome::Lost,
    );
    agent_access.transact_write("test.control.forged_mirror", |txn| {
        let forged = &forged; let third = &third;
        Box::pin(async move {
            txn.execute_with_variables(&format!(r#"mutation($input: AgentToolControlMutationInputArg!) {{ update_AgentToolControl(docID: "{}", input: $input) {{ _docID }} }}"#, third), &serde_json::json!({"input": {"outcome_json": serde_json::to_string(forged)?}})).await?;
            Ok::<_, anyhow::Error>(())
        })
    }).await.unwrap();
    assert!(
        read_receipt(
            &user_access,
            runtime.did(),
            &third,
            tool_doc,
            "process_stop"
        )
        .await
        .is_err(),
        "a modified outcome cannot reuse an agent signature"
    );
    let _claimed_before_restart = claim(&node, &agent_access, &agent, &fifth)
        .await
        .unwrap()
        .unwrap();
    let fifth_rows = agent_access.execute(&claim_query(&fifth)).await.unwrap();
    let fifth_claim = fifth_rows["data"]["AgentToolControlClaim"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    user_access
        .delete_actor_relationship("AgentToolControl", &fifth, "working_agent", &agent)
        .await
        .unwrap();
    drop(_claimed_before_restart);
    let recovered = recover_claim(&agent_access, &agent, runtime.did(), &fifth_claim)
        .await
        .unwrap()
        .expect("agent-owned claim retains the signed intent");
    assert!(
        execute_claimed(
            &node,
            &agent_access,
            &gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry::default(),
            &agent,
            recovered
        )
        .await
        .is_err(),
        "revoked intent access prevents mirroring"
    );
    let state = agent_access
        .execute(&format!(
            r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ lifecycle_state }} }}"#,
            tool_doc
        ))
        .await
        .unwrap();
    assert_eq!(
        state["data"]["AgentToolCall"][0]["lifecycle_state"], "cancelled",
        "the retained claim executes despite the revoked intent grant"
    );
    assert!(
        read_receipt(
            &user_access,
            runtime.did(),
            &fifth,
            tool_doc,
            "process_stop"
        )
        .await
        .unwrap()
        .is_none(),
        "the client does not inherit claim access"
    );
    let pause = Arc::new(ClaimPause {
        observed: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
        armed: std::sync::atomic::AtomicBool::new(true),
    });
    let paused = {
        let node = node.clone();
        let access = agent_access.clone();
        let agent = agent.clone();
        let doc = second.clone();
        let pause = pause.clone();
        tokio::spawn(async move { claim_paused(&node, &access, &agent, &doc, &pause).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), pause.observed.notified())
        .await
        .expect("claim did not reach its native authorization boundary");
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        admin.revoke_node_permission(&user.did().parse().unwrap(), NodePermission::DocumentUpdate),
    )
    .await
    .expect("native revocation did not finish while the claim was open")
    .unwrap();
    pause.resume.notify_one();
    claims.push((
        held(true, false, false),
        paused.await.unwrap().unwrap().is_some(),
    ));
    let retained = recover_claim(&agent_access, &agent, runtime.did(), &first_claim)
        .await
        .unwrap()
        .expect("the committed agent-owned claim survives later revocation");
    assert!(
        execute_claimed(
            &node,
            &agent_access,
            &gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry::default(),
            &agent,
            retained
        )
        .await
        .is_err(),
        "receipt publication rechecks revoked client authority"
    );
    let observed = read_receipt(
        &user_access,
        runtime.did(),
        &first,
        tool_doc,
        "process_stop",
    )
    .await
    .unwrap();
    publications.push((false, observed.is_some()));
    let rows = agent_access.execute(&claim_query(&first)).await.unwrap();
    let signed = rows["data"]["AgentToolControlClaim"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|row| row["receipt_json"].as_str().filter(|raw| *raw != "{}"))
        .expect("the agent retained its signed result");
    let receipt: gents_protocol::process_control::ToolControlReceipt =
        serde_json::from_str(signed).unwrap();
    assert!(runtime
        .verify(
            &binding.agent_did,
            &receipt.signing_payload().unwrap(),
            &receipt.signature
        )
        .await
        .unwrap());
    assert_eq!(claim_cases.len(), claims.len());
    for case in &claim_cases {
        let input = &case.input;
        let key = (
            input.claimant.as_str(),
            input.owner.as_deref(),
            input.requested_id.as_str(),
            input.requested_doc.as_str(),
            input.read,
            input.update,
            input.invoke,
            input.current_revision,
        );
        let [(_, claimed)] = claims
            .iter()
            .filter(|(built, _)| *built == key)
            .collect::<Vec<_>>()[..]
        else {
            panic!("the scenario builds {input:?} exactly once");
        };
        case.check(*claimed);
    }
    assert_eq!(grant_cases.len(), publications.len());
    for (case, (grant, published)) in grant_cases.iter().zip(publications) {
        assert_eq!(
            case.input.authority, grant,
            "the served scenario publishes {:?}",
            case.input
        );
        case.check(published);
    }
    node.shutdown().await.unwrap();
}

/// Two submissions of one signed tool-control intent race: the second commits
/// while the first is open. `AgentToolControl (client_did, intent_id)` is a
/// unique index, so the first meets a conflict, rebuilds, and finds the
/// winner's intent; one intent is saved.
#[tokio::test]
async fn concurrent_submissions_of_one_tool_control_intent_save_one_intent() {
    use gents_protocol::tool_call::AwaitMode;
    use gents_toolcalls::call::control::client::{prepare, submit, ClientControlError};
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        publish_accepted_on_claimed_request, AcceptedFixtureCall,
    };

    let home = tempfile::tempdir().unwrap();
    let user = KeyIdentity::load_or_create(home.path().join("user.key"), None).unwrap();
    let (db, runtime) = serve_client_node(
        "concurrent-tool-control-intent-submissi",
        gents_automation::lifecycle_hooks::composition(),
    )
    .await;
    let runtime: Arc<dyn NodeIdentity> = Arc::new(runtime);
    let node = db.node.clone();
    grant_operator_user(&node, runtime.as_ref(), &user).await;
    let binding = gents_store::identity::provision_agent_identity(runtime.as_ref()).unwrap();
    let admin = ConfigAccess::local_as(node.clone(), runtime.did().parse().unwrap());
    for permission in [
        NodePermission::CollectionGet,
        NodePermission::DocumentRead,
        NodePermission::DocumentUpdate,
        NodePermission::DacRelationAdd,
    ] {
        admin
            .grant_node_permission(&binding.agent_did.parse().unwrap(), permission)
            .await
            .unwrap();
    }
    let user_access = db.client_access(&user);
    seed_owned_agent(&user_access, runtime.did(), &binding).await;
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "tool-control-twin-request",
        RequestScope::new(
            runtime.did(),
            user.did(),
            &binding.agent_did,
            "tool-control-twin-session",
        ),
        "run",
        "interactive",
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        AgentRequestAdmissionRecord::client(user.did()),
    );
    create.session_doc_id = Some(reserve_goal_session(&user_access, &create).await.unwrap());
    let rows = user_access.execute("{ Agent { _docID } }").await.unwrap();
    create.agent_doc_id = Some(rows["data"]["Agent"][0]["_docID"].as_str().unwrap().into());
    gents_session::request::admission::sign_agent_request_create(&user, &mut create)
        .await
        .unwrap();
    submit_client_request(&user_access, &create).await.unwrap();
    let agent: identity::Did = binding.agent_did.parse().unwrap();
    let agent_identity =
        gents_store::identity::resolve_agent_identity(runtime.as_ref(), &binding).unwrap();
    let agent_access =
        ConfigAccess::local_managed_agent(node.clone(), agent, agent_identity.as_ref()).unwrap();
    let response = agent_access
        .execute(&format!(
            "{{ AgentRequest {{ {} }} }}",
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
        ))
        .await
        .unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
    let (_owner, authority) = gents_p2p::p2p_reconcile::enrollment_authority_channel();
    let verifier = AgentRequestAdmissionVerifier::new(node.clone(), runtime.clone(), authority);
    let (request, admission) = verifier
        .verify_fresh_for_claim(&AgentRequest::try_from(row).unwrap(), &binding.agent_did)
        .await
        .unwrap();
    let mut lifecycle = RequestLifecycle::new_with_execution_binding(
        node.clone(),
        request,
        60,
        ExecutionOrigin::Interactive,
        String::new(),
    );
    lifecycle
        .bind_managed_agent(agent_identity.as_ref())
        .unwrap();
    lifecycle.set_client_claim_admission(admission);
    assert!(matches!(
        lifecycle.claim_with_identity().await,
        Ok(ClaimOutcome::Claimed)
    ));
    let tool = publish_accepted_on_claimed_request(
        node.clone(),
        &mut lifecycle,
        runtime.did(),
        AcceptedFixtureCall {
            turn: 0,
            tool_name: "bash",
            tool_call_id: "control-twin-call",
            arguments: serde_json::json!({"command":"work"}),
            await_mode: AwaitMode::Background,
            start_running: false,
        },
    )
    .await
    .unwrap();
    let intent = prepare(
        &user_access,
        &user,
        runtime.did(),
        tool.doc_id().unwrap(),
        Some(("tool-control-twin-session", "control-twin-call")),
        "process_stop",
    )
    .await
    .unwrap();
    let twin = std::sync::Mutex::new(None);
    let (first, paused) =
        gents_store::config_client::ConfigApplyTxn::with_concurrent_write_before_commit(
            submit(&user_access, &intent),
            async {
                *twin.lock().unwrap() = Some(submit(&user_access, &intent).await);
            },
        )
        .await;
    assert!(paused, "the twin must commit inside the first submission");
    let winner = twin
        .into_inner()
        .unwrap()
        .unwrap()
        .expect("the twin saves the intent");
    assert!(
        matches!(&first, Err(ClientControlError::Unconfirmed { intent_doc_id, .. }) if *intent_doc_id == winner),
        "the rebuilt submission finds the winner's intent: {first:?}"
    );
    let saved = agent_access
        .execute(&format!(
            r#"{{ AgentToolControl(filter: {{intent_id: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&intent.intent_id)
        ))
        .await
        .unwrap();
    assert_eq!(
        saved["data"]["AgentToolControl"].as_array().unwrap().len(),
        1,
        "one intent is saved: {saved}"
    );
    node.shutdown().await.unwrap();
}
