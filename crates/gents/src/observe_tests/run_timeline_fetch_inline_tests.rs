use gents_observe::observe::run_timeline_fetch::{load_run_timeline, load_run_timeline_rows};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use serde_json::Value;
use std::collections::BTreeMap;

fn created_doc_id(response: &defra_node::QueryResponse, field: &str) -> String {
    let alternate = field
        .strip_prefix("create_")
        .map(|collection| format!("add_{collection}"));
    let created = response
        .data
        .as_ref()
        .and_then(|data| {
            data.get(field)
                .or_else(|| alternate.as_deref().and_then(|field| data.get(field)))
        })
        .expect("create response field");
    created
        .as_array()
        .and_then(|rows| rows.first())
        .unwrap_or(created)
        .get("_docID")
        .and_then(Value::as_str)
        .expect("created _docID")
        .to_string()
}

#[nuclei::test]
async fn job_rows_keep_child_request_id_none() {
    use gents_protocol::tool_call::AwaitMode;
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        published_admission_with_owner, PublishedAdmissionOptions,
    };

    let (fixture, root) = published_admission_with_owner(PublishedAdmissionOptions {
        name: "job-timeline".into(),
        tool_name: Some("workflow".into()),
        await_mode: AwaitMode::Background,
        job_pin: true,
        composition: gents_observe::lifecycle_hooks::composition(),
        ..Default::default()
    })
    .await
    .unwrap();
    let node = &fixture.node;
    let root_id = root.request().request_id.clone();
    let root_doc_id = root.request().doc_id.clone();
    let tool_doc_id = fixture.tool.doc_id().unwrap().to_owned();
    let tool_call_id = fixture.tool.tool_call_id().to_owned();
    for slot in ["alpha", "beta"] {
        let input = serde_json::json!({
            "request_id": format!("job-child-{slot}"),
            "purpose": "normal", "node_did": fixture.node_did,
            "agent_did": root.request().agent_did,
            "session_id": format!("job-child-session-{slot}"),
            "content": "child", "lifecycle_state": "completed", "backend_id": "",
            "created_at": "2026-08-26T00:00:00Z", "retry_count": 0, "request_hop": 1,
            "caused_by_parent_request_id": root_id,
            "caused_by_parent_request_doc_id": root_doc_id,
            "caused_by_parent_tool_call_id": tool_call_id,
            "caused_by_parent_tool_call_doc_id": tool_doc_id,
        });
        fixture.client.transact_write("test.timeline.historical_child", |txn| {
            let input = &input;
            Box::pin(async move {
                let response = txn.execute_client_signed_create(
                    "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                    &serde_json::json!({"input":gents_store::test_support::filed_input_in_txn(txn, "AgentRequest", serde_json::json!(input)).await}), gents_protocol::schemas::AGENT_REQUEST,
                ).await?;
                gents_store::graphql::created_doc_id(&response, "AgentRequest")?;
                Ok::<_, anyhow::Error>(())
            })
        }).await.unwrap();
    }
    let rows = load_run_timeline_rows(&fixture.client, &root_id)
        .await
        .unwrap();

    let job = rows
        .tool_calls
        .iter()
        .find(|row| row.tool_call_id == tool_call_id)
        .expect("the job row");
    assert_eq!(job.child_request_id, None);
    node.shutdown().await.expect("node shutdown");
    nuclei::fs::remove_dir_all(fixture.path).await.unwrap();
}

#[nuclei::test]
async fn fetches_complete_inference_provenance() {
    let node_db = gents_store::test_support::TestStore::start(
        "fetches-complete-inference-provenance",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let node = node_db.node.clone();
    gents_store::schema::ensure_runtime_schemas(node.as_ref())
        .await
        .unwrap();

    let response = node
        .execute(
            &gents_store::test_support::filed_rows(
                &node,
                r#"mutation {
                create_AgentSession(input: {
                    session_id: "session-timeline"
                    node_did: "did:test:agent"
                    agent_did: "general"
                    created_at: "2026-08-14T12:00:00Z"
                }) { _docID }
                create_AgentRequest(input: {
                    request_id: "request-timeline"
                    purpose: "normal"
                    node_did: "did:test:agent"
                    agent_did: "general"
                    session_id: "session-timeline"
                    content: "run"
                    lifecycle_state: "completed"
                    created_at: "2026-08-14T12:00:00Z"
                }) { _docID }
            }"#,
            )
            .await,
        )
        .await;
    assert!(
        !response.has_errors(),
        "seed request: {:?}",
        response.errors
    );
    let request_doc_id = created_doc_id(&response, "create_AgentRequest");

    let response = node
        .execute(
            &gents_store::test_support::filed_rows(
                &node,
                &format!(
                    r#"mutation {{
                create_InferenceCall(input: {{
                    call_id: "inference-1"
                    session_id: "session-timeline"
                    runtime_instance_id: "runtime-a"
                    request_id: "request-timeline"
                    request_doc_id: "{request_doc_id}"
                    call_seq: 1
                    backend_id: "backend-a"
                    agent_did: "general"
                    node_did: "did:test:agent"
                    call_kind: "inference"
                    attempt: 1
                    call_state: "completed"
                    queued_at: "2026-08-14T12:00:01Z"
                    priority: 7
                    queue_depth_at_enqueue: 3
                    controller_generation: 11
                    backend_config_fingerprint: "InferenceBackend synthetic-inline-secret"
                    prompt_tokens: 10
                    completion_tokens: 5
                    cached_input_tokens: 2
                }}) {{ _docID }}
            }}"#,
                ),
            )
            .await,
        )
        .await;
    assert!(!response.has_errors(), "seed calls: {:?}", response.errors);
    let access = ConfigAccess::local(node.clone());
    let timeline = load_run_timeline(&access, "request-timeline")
        .await
        .expect("load timeline");
    let inference = timeline.events.iter().find_map(|event| match event {
        gents_observe::observe::run_timeline::events::RunTimelineEvent::InferenceCall(
            inference,
        ) => Some(inference),
        _ => None,
    });
    let inference = inference.expect("inference event");
    assert_eq!(inference.runtime_instance_id.as_deref(), Some("runtime-a"));
    assert_eq!(inference.priority, Some(7));
    assert_eq!(inference.queue_depth_at_enqueue, Some(3));
    assert_eq!(inference.controller_generation, Some(11));
    assert_eq!(inference.backend_config_fingerprint, None);
    assert!(!serde_json::to_string(&timeline)
        .unwrap()
        .contains("synthetic-inline-secret"));

    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn call_rows_carry_the_serving_account() {
    use gents_inference::auth::credential::{list_accounts, remove_account_in_txn, store_sign_in};
    use gents_toolcalls::call::lifecycle::admission_fixture::{
        published_admission_with_owner, PublishedAdmissionOptions,
    };
    let (fixture, owner) = published_admission_with_owner(PublishedAdmissionOptions {
        name: "timeline-account-labels".into(),
        start_running: false,
        composition: gents_observe::lifecycle_hooks::composition(),
        ..Default::default()
    })
    .await
    .unwrap();
    let node = fixture.node.clone();
    let did = fixture.node_did.as_str();
    let access = fixture.client.clone();
    let admin = ConfigAccess::local_as(node.clone(), identity::Did::new(did).unwrap());
    admin
        .grant_node_permission(
            &identity::Did::new(fixture.requester_identity.did()).unwrap(),
            gents_store::config_client::NodePermission::DocumentDelete,
        )
        .await
        .unwrap();
    let agent_access = ConfigAccess::local_with_agent_signer(
        node.clone(),
        identity::Did::new(&owner.request().agent_did).unwrap(),
        owner.managed_agent_signer().unwrap(),
    )
    .unwrap();
    let request_id = owner.request().request_id.clone();
    let request_doc_id = owner.request().doc_id.clone();
    let session_id = owner.request().session_id.clone();
    let session = access
        .execute(&format!(
            r#"{{AgentSession(filter: {{session_id: {{_eq: "{}"}}}}, limit: 2) {{_docID}}}}"#,
            escape_graphql_string(&session_id)
        ))
        .await
        .unwrap();
    let [session] = session["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("one physical session")
    };
    let session_doc = session["_docID"].as_str().unwrap().to_owned();
    let spec = gents_inference::backends::setup::connection_spec(
        gents_inference::backends::setup::InferenceProviderId::Anthropic,
        gents_inference::backends::setup::InferenceAuthMethod::ClaudeOauth,
        "",
    )
    .unwrap();
    let original = serde_json::from_value(serde_json::json!({
        "node_did": did, "backend_id": "claude", "name": "Claude",
        "provider_kind": spec.provider_kind, "endpoint": spec.endpoint,
        "auth": {"kind": "node_oauth"},
    }))
    .unwrap();
    gents_documents::write_inference_backend_document(
        &access,
        &original,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let sign_in = |who: &str| {
        gents_inference::auth::claude::credential_from_login_tokens(
            did,
            gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER,
            &gents_inference::auth::claude::ClaudeLoginTokens {
                access_token: "access-SECRET".into(),
                refresh_token: format!("refresh-SECRET-{who}"),
                expires_in: Some(3600),
                scope: None,
                account_id: Some("IDENTITY".into()),
                organization_uuid: Some("org-KEY-SENTINEL".into()),
                account_uuid: Some(format!("account-KEY-SENTINEL-{who}")),
            },
            chrono::Utc::now(),
        )
    };
    store_sign_in(&access, sign_in("a"), None).await.unwrap();
    let b = store_sign_in(&access, sign_in("b"), Some("label-b"))
        .await
        .unwrap();
    let b_backend = format!(
        "{}-{}",
        gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER,
        b.credential.account_ref.as_deref().unwrap()
    );
    let at = |minutes: i64| (chrono::Utc::now() + chrono::Duration::minutes(minutes)).to_rfc3339();
    let call = |call_id: &str, seq: i64, backend_id: &str, kind: &str, started_at: &str| {
        serde_json::json!({
            "call_id": call_id, "request_id": request_id,
            "request_doc_id": request_doc_id, "session_id": session_id,
            "call_seq": seq, "backend_id": backend_id, "node_did": did,
            "agent_did": owner.request().agent_did, "call_kind": kind,
            "attempt": 1, "call_state": "completed", "started_at": started_at,
        })
    };
    let publish_call = |input: serde_json::Value| {
        let access = &agent_access;
        let session_doc = &session_doc;
        async move {
            access.transact_write("test.timeline.account_call", |txn| {
                let input = &input;
                Box::pin(async move {
                    let response = txn.execute_with_variables(
                        "mutation($input: InferenceCallMutationInputArg!) {create_InferenceCall(input: $input) {_docID}}",
                        &gents_store::test_support::filed_under(input, session_doc),
                    ).await?;
                    let doc = gents_store::graphql::created_doc_id(&response, "InferenceCall")?;
                    txn.add_resource_relationship("InferenceCall", &doc, "parent", "sessions", session_doc).await?;
                    Ok::<_, anyhow::Error>(())
                })
            }).await.unwrap();
        }
    };
    for input in [
        call("call-a", 1, "claude", "inference", &at(1)),
        call("call-b", 2, &b_backend, "compaction", &at(1)),
        call("call-gone", 3, "deleted-backend", "inference", &at(1)),
    ] {
        publish_call(input).await;
    }
    let accounts = || async {
        let timeline = load_run_timeline(&access, &request_id)
            .await
            .expect("load timeline");
        let text = serde_json::to_string(&timeline).unwrap();
        for secret in ["SECRET", "IDENTITY", "KEY-SENTINEL"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        timeline
            .events
            .into_iter()
            .filter_map(|event| match event {
                gents_observe::observe::run_timeline::events::RunTimelineEvent::InferenceCall(
                    call,
                ) => Some((call.call_id, call.account)),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>()
    };
    let label = |label: &str| Some(label.to_string());
    assert_eq!(
        accounts().await,
        BTreeMap::from([
            ("call-a".to_string(), label("Claude")),
            ("call-b".to_string(), label("label-b")),
            ("call-gone".to_string(), None),
        ])
    );

    for account in list_accounts(&access, did).await.unwrap() {
        access
            .transact_write("test.remove", |txn| {
                let credential_id = account.credential_id.clone();
                Box::pin(async move { remove_account_in_txn(txn, did, &credential_id).await })
            })
            .await
            .unwrap();
    }
    let reused = store_sign_in(&access, sign_in("new"), Some("label-new"))
        .await
        .unwrap();
    assert_eq!(reused.credential.account_ref, None, "the original slot");
    access.transact_write("test.connected_at", |txn| {
        let doc = escape_graphql_string(&reused.doc_id);
        let connected_at = at(60);
        Box::pin(async move {
            txn.execute_client_signed_update(
                &format!(r#"mutation($input: OAuthCredentialMutationInputArg!) {{update_OAuthCredential(filter: {{_docID: {{_eq: "{doc}"}}}}, input: $input) {{_docID}}}}"#),
                &serde_json::json!({"input": {"connected_at": connected_at}}),
                gents_protocol::schemas::OAUTH_CREDENTIAL,
            ).await?;
            Ok::<_, anyhow::Error>(())
        })
    }).await.unwrap();
    publish_call(call("call-later", 4, "claude", "inference", &at(120))).await;
    let after = accounts().await;
    assert_eq!(after["call-a"], None, "before the reused slot's sign-in");
    assert_eq!(after["call-later"], label("label-new"));
    drop(owner);
    node.shutdown().await.expect("node shutdown");
    std::fs::remove_dir_all(fixture.path).unwrap();
}

#[nuclei::test]
async fn fetches_native_goal_history_without_projecting_usage_only_commits() {
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
    };
    use gents_store::identity::NodeIdentity;
    let node_db = gents_documents::test_support::SignedHome::start(
        "fetches-native-goal-history-without-proj",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&node_db).await;
    let node = node_db.node.clone();
    let root = gents_store::test_support::held_runtime_identity(node_db.node_identity.did());
    let agent = gents_store::identity::resolve_agent_identity(&root, &binding).unwrap();
    gents_store::schema::ensure_runtime_schemas(node.as_ref())
        .await
        .unwrap();
    let access = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did()).unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    access
        .transact_write("test.timeline_session", |txn| {
            Box::pin(gents_session::session::ensure_session_in_txn(
                txn,
                gents_session::session::NewAgentSession {
                    session_id: "session-goal-history",
                    node_did: root.did(),
                    agent_did: agent.did(),
                    requester_did: Some(agent.did()),
                    title: None,
                    provenance: None,
                    created_at: "2026-08-14T12:00:00Z",
                },
            ))
        })
        .await
        .unwrap();
    let mut request = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "request-goal-history",
        RequestScope::new(root.did(), agent.did(), agent.did(), "session-goal-history"),
        "ship the timeline",
        "interactive",
        "2026-08-14T12:00:00Z",
        AgentRequestAdmissionRecord::local_self(agent.did()),
    );
    gents_session::request::admission::sign_agent_request_create(agent.as_ref(), &mut request)
        .await
        .unwrap();
    let response = access
        .write(
            "test.timeline_request",
            &gents_store::test_support::filed_rows_as(
                &access,
                &request.graphql_mutation().unwrap(),
            )
            .await,
        )
        .await
        .unwrap();
    let request_doc = gents_store::graphql::created_doc_id(&response, "AgentRequest").unwrap();
    access.write("test.timeline_terminal", &format!(r#"mutation {{ update_AgentRequest(docID: "{}", input: {{lifecycle_state: "completed"}}) {{_docID}} }}"#, gents_store::graphql::escape_graphql_string(&request_doc))).await.unwrap();
    let active = gents_observe::goal::seed_goal_from_access(
        &access,
        root.did(),
        "session-goal-history",
        Some("ship the timeline"),
        Some(gents_protocol::goal_status::GoalStatus::Active),
        None,
        None,
    )
    .await
    .expect("create goal");
    assert!(
        gents_observe::goal::update_goal_fields_if_status_from_access(
            &access,
            &active,
            gents_protocol::goal_status::GoalStatus::Active,
            r#"tokens_used: 1200, active_time_seconds: 4, updated_at: "2026-08-14T12:00:01Z""#,
        )
        .await
        .expect("write usage"),
        "the usage-only commit under test must be written"
    );
    gents_observe::goal::seed_goal_from_access(
        &access,
        root.did(),
        "session-goal-history",
        None,
        Some(gents_protocol::goal_status::GoalStatus::Paused),
        None,
        None,
    )
    .await
    .expect("pause goal");

    let timeline = load_run_timeline(&access, "request-goal-history")
        .await
        .expect("load timeline");
    let transitions = timeline
        .events
        .iter()
        .filter_map(|event| match event {
            gents_observe::observe::run_timeline::events::RunTimelineEvent::GoalTransition(
                event,
            ) => Some(event),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(transitions.len(), 2, "usage-only commit must be omitted");
    assert_eq!(transitions[0].state.status, "active");
    assert_eq!(transitions[1].state.status, "paused");
    assert!(!transitions[0].commit_cid.is_empty());
    assert!(!transitions[1].commit_cid.is_empty());
    assert_eq!(transitions[1].parents.len(), 1);
    assert_eq!(transitions[1].parents[0].state.status, "active");
    assert_ne!(
        transitions[1].parents[0].commit_cid, transitions[0].commit_cid,
        "the semantic event must preserve its immediate native usage-only parent",
    );

    node.shutdown().await.expect("node shutdown");
}
