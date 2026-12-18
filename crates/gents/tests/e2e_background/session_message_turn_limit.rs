use std::sync::Arc;

use gents::DocumentRuntimeOptions;
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_inference::resolved::DEFAULT_MAX_TURNS;
use gents_protocol::operations::session::SessionRef;
use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
use gents_session::request::lifecycle::{
    build_signed_client_request, submit_client_request, ExecutionOrigin, RequestIdentity,
    RequestSigner, RequestSpec,
};
use gents_store::config_client::{ConfigAccess, NodePermission};
use gents_store::graphql::escape_graphql_string;
use gents_store::{collection::Collection, identity::NodeIdentity};
use gents_tools::surface::ToolCeiling;
use serde::Deserialize;
use serde_json::json;

use crate::support::accepted_turn::AcceptedTurnRuntime;
use crate::support::fixtures::agent_target;
use crate::support::interrupt::BootedAgent;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_loop::loop_stream::WRAP_UP_REMINDER;
use gents_store::test_support::STALL_CEILING;

use crate::support::trial_store;
use gents_store::test_support::TestStore;

const CHILD_NAME: &str = "e2e-session-limit-child";
const BACKEND_ID: &str = "e2e-session-limit-backend";
const MODEL: &str = "e2e-session-limit-model";
const PARENT_TOOL_CALL_ID: &str = "e2e-session-limit-tool-call";
const PARENT_PROMPT: &str = "e2e-session-limit-parent-prompt";
const CHILD_PROMPT: &str = "e2e-session-limit-child-prompt";
const EXPLICIT_CHILD_MAX_TURNS: i64 = 3;
/// Lean `RequestEndReason.resolve .turnBudget`: the run spent the budget's last
/// turn on the wrap-up, which is a reply and so a `completed` request that still
/// records why it ended.
const TURN_BUDGET_END_REASON: &str = "turn_budget";

#[derive(Debug, Deserialize)]
struct ChildRequestRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    session_id: String,
    session_doc_id: Option<String>,
    agent_doc_id: Option<String>,
    relationships_pending: Option<bool>,
    agent_did: Option<String>,
    lifecycle_state: Option<String>,
    failure_reason: Option<String>,
    end_reason: Option<String>,
    max_turns: Option<i64>,
}

async fn configure_session_chain(
    db: &TestStore,
    owner: &dyn NodeIdentity,
    endpoint: &str,
    max_turns: Option<i64>,
) -> (String, String) {
    let node_did = db.node_identity.did();
    let access = db.client_access(owner);
    let admin = ConfigAccess::local_as(db.node.clone(), node_did.parse().unwrap());
    gents_store::identity::GrantSet::OperatorUser
        .grant(&admin, &owner.did().parse().unwrap())
        .await
        .expect("grant user operator access");
    let node = json!({"node_did": node_did, "enabled": true});
    let node_plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::Node,
        add: node.clone(),
        update: node,
    }])
    .unwrap();
    access
        .transact_write("test.session_limit.node", |txn| {
            let node_plan = &node_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    node_plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("create user-owned node");

    let user_did = owner.did().parse().unwrap();
    let parent = gents_store::identity::provision_agent_identity_authorized(
        &db.node,
        db.node_identity.as_ref(),
        &user_did,
    )
    .await
    .expect("provision parent agent");
    let child = gents_store::identity::provision_agent_identity_authorized(
        &db.node,
        db.node_identity.as_ref(),
        &user_did,
    )
    .await
    .expect("provision child agent");
    let mut documents = vec![
        (
            Collection::Node,
            json!({"node_did": node_did, "enabled": true}),
        ),
        (
            Collection::DefaultAgentSelection,
            json!({"node_did": node_did, "default_agent_did": parent.agent_did}),
        ),
        (
            Collection::InferenceBackend,
            json!({
                "node_did": node_did, "backend_id": BACKEND_ID, "name": BACKEND_ID,
                "provider_kind": "OpenAiCompatible", "openai_wire_api": "chat_completions",
                "endpoint": endpoint, "auth": {"kind": "unauthenticated"},
                "max_concurrent": 1, "max_queue_depth": 100, "enabled": true
            }),
        ),
        (
            Collection::AgentTarget,
            serde_json::to_value(agent_target(
                node_did,
                CHILD_NAME,
                node_did,
                &child.agent_did,
            ))
            .unwrap(),
        ),
        (
            Collection::Tools,
            json!({"node_did": node_did, "tools_id": "parent-tools", "agents": {"enabled": true, "target_ids": [CHILD_NAME]}}),
        ),
        (
            Collection::AgentContext,
            json!({"node_did": node_did, "context_id": "parent-context", "tools_id": "parent-tools"}),
        ),
    ];
    for (binding, profile, context) in [
        (&parent, "parent-profile", Some("parent-context")),
        (&child, "child-profile", None),
    ] {
        let mut profile_doc = json!({"node_did": node_did, "profile_id": profile, "backend_id": BACKEND_ID, "model_name": MODEL});
        if profile == "child-profile" && max_turns.is_some() {
            profile_doc["execution_id"] = "child-execution".into();
        }
        documents.push((Collection::InferenceProfile, profile_doc));
        let mut agent = json!({"node_did": node_did, "agent_did": binding.agent_did, "creation_nonce": binding.creation_nonce, "inference_profile_id": profile, "enabled": true});
        if let Some(context) = context {
            agent["context_id"] = context.into();
        }
        documents.push((Collection::Agent, agent));
    }
    if let Some(max_turns) = max_turns {
        documents.push((Collection::InferenceExecution, json!({"node_did": node_did, "execution_id": "child-execution", "max_turns": max_turns})));
    }
    let plan = DesiredStateApplyPlan::new(
        documents
            .into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
    )
    .unwrap();
    access
        .transact_write("test.session_limit.configuration", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("create user-owned agent configuration");
    gents_inference::backends::registry::set_backend_probe_status_as(
        &admin, node_did, BACKEND_ID, "healthy",
    )
    .await
    .expect("record runtime backend health");
    (parent.agent_did, child.agent_did)
}

/// Republishes the parent's Tools with its agents group selecting no target.
async fn withdraw_child_target(db: &TestStore, owner: &dyn NodeIdentity) {
    let tools = json!({"node_did": db.node_identity.did(), "tools_id": "parent-tools", "agents": {"enabled": true}});
    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::Tools,
        add: tools.clone(),
        update: tools,
    }])
    .unwrap();
    db.client_access(owner)
        .transact_write("test.session_limit.withdraw_target", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("withdraw the configured agent target");
}

/// Whether `caller` holds native `invoke` on `target`'s Agent document, the
/// permission `agent_new` needs.
async fn may_invoke(db: &TestStore, access: &ConfigAccess, caller: &str, target: &str) -> bool {
    let agent = escape_graphql_string(target);
    let agents = access
        .execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{agent}" }} }}, limit: 2) {{ _docID }} }}"#
        ))
        .await
        .expect("read target Agent");
    let doc_id = agents["data"]["Agent"][0]["_docID"]
        .as_str()
        .expect("target Agent document")
        .to_owned();
    let caller: identity::Did = caller.parse().unwrap();
    let observer = ConfigAccess::local_as(db.node.clone(), db.node_identity.did().parse().unwrap());
    let decision = observer
        .transact_readonly("test.session_limit.invoke", |txn| {
            let doc_id = doc_id.clone();
            let caller = caller.clone();
            Box::pin(async move {
                txn.observe_document_access(
                    &caller,
                    "Agent",
                    &[doc_id],
                    gents::defra_node::DocumentAccessMode::Named {
                        permission: "invoke".to_owned(),
                        node_permission: NodePermission::DocumentUpdate,
                    },
                )
                .await
            })
        })
        .await
        .expect("observe the caller's invoke permission");
    decision == [gents::defra_node::DocumentAccessDecision::Visible]
}

async fn child_of(
    access: &ConfigAccess,
    parent_request_id: &str,
    child_did: &str,
) -> Option<ChildRequestRow> {
    let escaped = escape_graphql_string(parent_request_id);
    let response = access.execute(&format!(r#"{{ AgentRequest(filter: {{ caused_by_parent_request_id: {{ _eq: "{escaped}" }} }}) {{ _docID session_id session_doc_id agent_doc_id relationships_pending agent_did lifecycle_state failure_reason end_reason max_turns }} }}"#)).await.expect("read child request");
    response["data"]["AgentRequest"]
        .as_array()
        .into_iter()
        .flatten()
        .cloned()
        .map(|row| serde_json::from_value::<ChildRequestRow>(row).expect("decode child request"))
        .find(|row| row.agent_did.as_deref() == Some(child_did))
}

/// What the chain has done before its child terminalizes, as the parent reads
/// it: request states, tool-call states and transcript rows. A lease renewal
/// changes none of these, so an owner that renews but makes no progress still
/// reaches the hang ceiling (`WallClockBound`, `MCWallClockBoundStalledOwner`).
const CHAIN_PROGRESS: &str = r#"{ AgentRequest { _docID lifecycle_state } AgentToolCall { _docID lifecycle_state } AgentMessage { _docID } }"#;

/// Waits for the child request to terminalize, failing only once the chain
/// has made no progress for [`STALL_CEILING`]. The chain is two parent turns,
/// three child turns with their tool calls and the sessions' title audits, all
/// through one backend permit; a fixed window failed it whenever the host ran
/// it slower than the window (`MCWallClockBoundFixedWindow`).
async fn wait_for_terminal_child(
    db: &TestStore,
    access: &ConfigAccess,
    parent_request_id: &str,
    parent_did: &str,
    child_did: &str,
    runtime: &AcceptedTurnRuntime,
) -> ChildRequestRow {
    let mut changes = gents_store::subscription_source::subscribe_collections(
        &db.node,
        ["AgentRequest", "AgentToolCall", "AgentMessage"],
    )
    .unwrap();
    let parent = ConfigAccess::local_as(db.node.clone(), parent_did.parse().unwrap());
    let mut progress = None;
    let mut progressed_at = nuclei::time::Instant::now();
    loop {
        if let Some(child) = child_of(&parent, parent_request_id, child_did).await {
            if matches!(
                child.lifecycle_state.as_deref(),
                Some("completed") | Some("failed")
            ) {
                let user_view = child_of(access, parent_request_id, child_did)
                    .await
                    .expect("the originating user can read the child request");
                assert_eq!(user_view.doc_id, child.doc_id);
                assert_eq!(child.relationships_pending, Some(false));
                let selected = ConfigAccess::local_as(db.node.clone(), child_did.parse().unwrap());
                let selected_view = child_of(&selected, parent_request_id, child_did)
                    .await
                    .expect("the selected agent can read its child request");
                assert_eq!(selected_view.doc_id, child.doc_id);
                let session = escape_graphql_string(&child.session_id);
                let visible = access.execute(&format!(r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{session}" }} }}, limit: 2) {{ _docID }} }}"#)).await.expect("read child session as originating user");
                let rows = visible["data"]["AgentSession"].as_array().unwrap();
                assert_eq!(rows.len(), 1, "originating user can read the child session");
                let doc_id = rows[0]["_docID"].as_str().unwrap().to_owned();
                assert_eq!(child.session_doc_id.as_deref(), Some(doc_id.as_str()));
                let agent = escape_graphql_string(child_did);
                let agents = access.execute(&format!(r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{agent}" }} }}, limit: 2) {{ _docID }} }}"#)).await.expect("read selected Agent as originating user");
                let agents = agents["data"]["Agent"].as_array().unwrap();
                assert_eq!(
                    agents.len(),
                    1,
                    "originating user can read the selected Agent"
                );
                assert_eq!(child.agent_doc_id.as_deref(), agents[0]["_docID"].as_str());
                let user: identity::Did = access.actor_did().unwrap().parse().unwrap();
                // ACP decisions are observed on the embedded node; the
                // client-signed HTTP transport carries no authorization probe.
                let observer = ConfigAccess::local_as(
                    db.node.clone(),
                    db.node_identity.did().parse().unwrap(),
                );
                let permissions = observer
                    .transact_readonly("test.child_session_control", |txn| {
                        let doc_id = doc_id.clone();
                        let user = user.clone();
                        Box::pin(async move {
                            txn.observe_document_access(
                                &user,
                                "AgentSession",
                                &[doc_id],
                                gents::defra_node::DocumentAccessMode::Named {
                                    permission: "update".to_owned(),
                                    node_permission: NodePermission::DocumentUpdate,
                                },
                            )
                            .await
                        })
                    })
                    .await
                    .expect("observe originating user's child-session control permission");
                assert_eq!(
                    permissions,
                    [gents::defra_node::DocumentAccessDecision::Visible]
                );
                return child;
            }
        }
        let observed = parent
            .execute(CHAIN_PROGRESS)
            .await
            .expect("read chain progress as the parent agent");
        if progress.as_ref() != Some(&observed) {
            progress = Some(observed);
            progressed_at = nuclei::time::Instant::now();
        }
        let ceiling = progressed_at + STALL_CEILING;
        if nuclei::time::Instant::now() >= ceiling {
            let query = r#"{ AgentRequest { _docID request_id agent_did requester_did session_id lifecycle_state failure_reason terminal_output relationships_pending caused_by_parent_request_id } AgentToolCall { _docID request_id agent_did creator_did parent_linked tool_name tool_call_id lifecycle_state tool_failure_class terminal_output } AgentSession { _docID session_id requester_did agent_did relationships_pending } AgentMessage { _docID request_doc_id session_id agent_did role blocks parent_linked } }"#;
            let child = ConfigAccess::local_as(db.node.clone(), child_did.parse().unwrap());
            let snapshots = [
                ("user", access.execute(query).await),
                ("parent agent", parent.execute(query).await),
                ("child agent", child.execute(query).await),
            ];
            panic!(
                "no progress toward a terminal child of {parent_request_id} for {STALL_CEILING:?}; actor-scoped rows: {snapshots:?}; provider bodies: {:?}",
                runtime.backend.observed_completion_bodies()
            );
        }
        let _ = nuclei::time::timeout_at(ceiling, changes.recv()).await;
    }
}

fn child_tool_turn(index: usize) -> StreamResponse {
    StreamResponse::streams(
        CHILD_PROMPT,
        vec![StreamChunk::tool_call(
            format!("e2e-session-limit-turn-{index}"),
            "discover_tools",
            "{}".to_string(),
        )],
    )
}

async fn start_child_session(
    db: &TestStore,
    request_id: &str,
    session_id: &str,
    child_responses: Vec<StreamResponse>,
    max_turns: Option<i64>,
    withdraw_target: bool,
) -> (String, String, ConfigAccess, AcceptedTurnRuntime) {
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![
            StreamPlan::current_authored_user(
                PARENT_PROMPT,
                vec![
                    StreamResponse::streams(
                        PARENT_PROMPT,
                        vec![StreamChunk::tool_call(
                            PARENT_TOOL_CALL_ID,
                            gents_protocol::tool_names::AGENT_TOOL_NAME,
                            json!({"argv": ["new", CHILD_NAME], "options": {"prompt": CHILD_PROMPT}}).to_string(),
                        )],
                    ),
                    StreamResponse::completes(PARENT_PROMPT, ["parent complete"]),
                ],
            ),
            StreamPlan::current_authored_user(CHILD_PROMPT, child_responses),
        ],
    )
    .expect("start backend");
    let user = gents_store::test_support::test_identity("session-limit-user");
    let (parent_did, child_did) =
        configure_session_chain(db, &user, backend.endpoint(), max_turns).await;
    let access = db.client_access(&user);
    assert!(
        may_invoke(db, &access, &parent_did, &child_did).await,
        "configuring the agent target grants the parent invoke on the child Agent"
    );
    if withdraw_target {
        withdraw_child_target(db, &user).await;
        assert!(
            !may_invoke(db, &access, &parent_did, &child_did).await,
            "withdrawing the agent target revokes the parent's invoke on the child Agent"
        );
    }
    let request = build_signed_client_request(
        &access,
        RequestSpec::new(
            RequestPurpose::Normal,
            RequestIdentity {
                request_id: request_id.into(),
                node_did: db.node_identity.did().into(),
                requester_did: Some(user.did().into()),
                agent_did: parent_did.clone(),
                session_id: session_id.into(),
                content: PARENT_PROMPT.into(),
                execution_origin: ExecutionOrigin::Interactive,
                created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            },
            AgentRequestAdmissionRecord::client(user.did()),
        ),
        RequestSigner::Identity(&user),
    )
    .await
    .expect("build signed client request");
    submit_client_request(&access, &request)
        .await
        .expect("publish client request");
    let identity: Arc<dyn NodeIdentity> = db.node_identity.clone();
    let (running, _agent) = gents::runtime::embedded::boot_runtime(
        db,
        identity,
        DocumentRuntimeOptions {
            tool_ceiling: ToolCeiling::meta_only(),
            ..Default::default()
        },
    )
    .await
    .expect("boot child-limit runtime");
    let runtime = AcceptedTurnRuntime {
        runtime: BootedAgent::from_running(running),
        backend,
    };
    (parent_did, child_did, access, runtime)
}

#[nuclei::test]
async fn started_session_loop_enforces_its_execution_documents_turn_limit() {
    let db = trial_store("e2e-session-limit-explicit").await;
    let (parent_did, child_did, access, runtime) = start_child_session(
        &db,
        "e2e-session-limit-explicit-request",
        "e2e-session-limit-explicit-session",
        (0..8).map(child_tool_turn).collect(),
        Some(EXPLICIT_CHILD_MAX_TURNS),
        false,
    )
    .await;
    let child = wait_for_terminal_child(
        &db,
        &access,
        "e2e-session-limit-explicit-request",
        &parent_did,
        &child_did,
        &runtime,
    )
    .await;
    assert_eq!(child.agent_did.as_deref(), Some(child_did.as_str()));
    assert_eq!(
        child.lifecycle_state.as_deref(),
        Some("completed"),
        "the wrap-up spends the budget's last turn on a reply, which is the run's answer"
    );
    assert_eq!(
        child.max_turns,
        Some(EXPLICIT_CHILD_MAX_TURNS),
        "the first claim pins the budget the run is enforced under"
    );
    // A run that answered records the bare end reason, so the provenance
    // sentence `MaxTurnsProvenance::describe` renders belongs to the failed
    // path alone: the knob that set the applied limit is read off the pin.
    assert_ne!(
        child.max_turns,
        Some(DEFAULT_MAX_TURNS as i64),
        "the run enforced the execution document's knob, not the built-in default"
    );
    let reason = child.end_reason.unwrap_or_default();
    assert_eq!(
        reason, TURN_BUDGET_END_REASON,
        "the run records the budget's wrap-up as why a reply it produced still ended"
    );
    assert!(
        child
            .failure_reason
            .as_deref()
            .unwrap_or_default()
            .is_empty(),
        "a run that answered keeps no failure account: {:?}",
        child.failure_reason
    );
    assert_session_reports_the_run(&db, &access, &child.session_id, &reason).await;
    assert_wrap_up_offers_no_tools(&runtime).await;
    runtime.runtime.shutdown().await;
}

/// The wrap-up spends the budget's last turn on a reply, so the request the
/// provider receives offers no tool and forbids calling one. Only the recorded
/// provider bodies show that decision.
async fn assert_wrap_up_offers_no_tools(runtime: &AcceptedTurnRuntime) {
    let bodies = runtime
        .backend
        .wait_for_completion_bodies("the wrap-up turn's request", |bodies| {
            bodies
                .iter()
                .any(|body| body.to_string().contains(WRAP_UP_REMINDER))
                .then(|| bodies.to_vec())
        })
        .await;
    let offered = |body: &serde_json::Value| {
        body["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty())
    };
    assert!(
        bodies
            .iter()
            .any(|body| offered(body) && !body.to_string().contains(WRAP_UP_REMINDER)),
        "the run's earlier turns offer the tools its wrap-up withholds: {bodies:?}"
    );
    let wrap_up: Vec<_> = bodies
        .iter()
        .filter(|body| body.to_string().contains(WRAP_UP_REMINDER))
        .collect();
    assert_eq!(
        wrap_up.len(),
        1,
        "the budget offers exactly one wrap-up turn: {bodies:?}"
    );
    let body = wrap_up[0];
    assert!(
        body.get("tools")
            .is_none_or(|tools| tools.as_array().is_some_and(Vec::is_empty)),
        "the wrap-up request must offer no tool: {body}"
    );
    assert_eq!(
        body["tool_choice"], "none",
        "the wrap-up request must forbid tool calls: {body}"
    );
}

/// The session surface reports the same run the request records: the budget the
/// first claim pinned, the turns its captures hold, and the reason it ended.
async fn assert_session_reports_the_run(
    db: &TestStore,
    access: &ConfigAccess,
    session_id: &str,
    reason: &str,
) {
    let entry = gents_session::operations::session::get(
        access,
        &SessionRef {
            node_did: db.node_identity.did().to_owned(),
            session_id: session_id.to_owned(),
            requester_did: None,
        },
    )
    .await
    .expect("read the child session as the originating user");
    assert_eq!(
        entry.turn_budget,
        Some(EXPLICIT_CHILD_MAX_TURNS as u64),
        "the session reports the budget the first claim pinned"
    );
    // The wrap-up *is* the budget's last turn, so the run dispatches exactly the
    // turns it was pinned to and never one past them.
    assert_eq!(
        entry.turns_used,
        Some(EXPLICIT_CHILD_MAX_TURNS as u64),
        "the run dispatched the budget's own turns, the wrap-up among them"
    );
    assert_eq!(
        entry.end_reason.as_deref(),
        Some(reason),
        "the session reports the loop's own account of why it stopped"
    );
    assert_eq!(
        entry.request_count, 1,
        "the child session's activity is its single child request"
    );
}

#[nuclei::test]
async fn agent_new_is_refused_once_its_configured_target_is_withdrawn() {
    const REQUEST_ID: &str = "e2e-session-limit-withdrawn-request";
    let db = trial_store("e2e-session-limit-withdrawn").await;
    let (_, child_did, access, runtime) = start_child_session(
        &db,
        REQUEST_ID,
        "e2e-session-limit-withdrawn-session",
        vec![StreamResponse::completes(CHILD_PROMPT, ["child done"])],
        None,
        true,
    )
    .await;
    crate::support::live_inference::wait_for_request_terminal(&access, REQUEST_ID).await;
    let child = ConfigAccess::local_as(db.node.clone(), child_did.parse().unwrap());
    for (viewer, view) in [("user", &access), ("child agent", &child)] {
        let opened = child_of(view, REQUEST_ID, &child_did).await;
        assert!(
            opened.is_none(),
            "agent_new must open no child session after the target is withdrawn ({viewer}): {opened:?}"
        );
    }
    runtime.runtime.shutdown().await;
}
