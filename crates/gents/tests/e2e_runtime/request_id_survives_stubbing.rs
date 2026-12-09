//! A parent that started a child with `agent new` still sees the child's
//! `session_id` and `request_id` in a later request, after the dispatch
//! receipt has become history, and the recovery call the stub shows returns
//! the call's stored output. Real embedded runtime over the scripted backend.

use std::sync::Arc;
use std::time::Duration;

use gents::DocumentRuntimeOptions;
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamResponse,
};
use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
use gents_session::request::lifecycle::{
    build_signed_client_request, submit_client_request, ExecutionOrigin, RequestIdentity,
    RequestSigner, RequestSpec,
};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::test_support::snapshot_reader::SnapshotReader;
use gents_store::test_support::TestStore;
use gents_store::{collection::Collection, identity::NodeIdentity};
use gents_tools::surface::ToolCeiling;
use serde_json::{json, Value};

use crate::support::fixtures::agent_target;
use crate::support::interrupt::BootedAgent;
use crate::support::trial_store;

const BACKEND_ID: &str = "stub-ids-backend";
const MODEL: &str = "stub-ids-model";
const TARGET: &str = "stub-ids-self";
const SESSION: &str = "stub-ids-parent-session";
const FIRST_REQUEST: &str = "stub-ids-request-1";
const SECOND_REQUEST: &str = "stub-ids-request-2";

/// The `agent new` call id. With an 8-byte call id the receipt (246 bytes)
/// is larger than its ID-bearing stub (222 bytes), so the receipt is stubbed
/// and the stub's recovery call can be run. The IDs must be in the block
/// whether or not it is stubbed.
const CALL_NEW: &str = "call-new";
const CALL_RECOVER: &str = "call-recover";
const CALL_SESSIONS: &str = "call-sessions";

// Prompt markers; none is a substring of another.
const PARENT_ONE: &str = "STUBIDS_PARENT_ONE";
const PARENT_TWO: &str = "STUBIDS_PARENT_TWO";
const CHILD: &str = "STUBIDS_CHILD_TASK";
const CHILD_REPLY: &str = "child final reply for the parent";

async fn apply_documents(
    access: &ConfigAccess,
    documents: Vec<(Collection, Value)>,
    label: &'static str,
) {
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
        .transact_write(label, |txn| {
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
        .expect(label);
}

async fn configure_agent(db: &TestStore, owner: &dyn NodeIdentity, endpoint: &str) -> String {
    let node_did = db.node_identity.did();
    let access = db.client_access(owner);
    let admin = ConfigAccess::local_as(db.node.clone(), node_did.parse().unwrap());
    let user_did = owner.did().parse().unwrap();
    gents_store::identity::GrantSet::OperatorUser
        .grant(&admin, &user_did)
        .await
        .expect("grant user operator access");
    let node = json!({"node_did": node_did, "enabled": true});
    apply_documents(
        &access,
        vec![(Collection::Node, node.clone())],
        "test.stub_ids.node",
    )
    .await;
    let binding = gents_store::identity::provision_agent_identity_authorized(
        &db.node,
        db.node_identity.as_ref(),
        &user_did,
    )
    .await
    .expect("provision agent");
    apply_documents(
        &access,
        vec![
            (Collection::Node, node),
            (
                Collection::DefaultAgentSelection,
                json!({"node_did": node_did, "default_agent_did": binding.agent_did}),
            ),
            (
                Collection::InferenceBackend,
                json!({
                    "node_did": node_did, "backend_id": BACKEND_ID, "name": BACKEND_ID,
                    "provider_kind": "OpenAiCompatible", "openai_wire_api": "chat_completions",
                    "endpoint": endpoint, "auth": {"kind": "unauthenticated"},
                    "max_concurrent": 8, "max_queue_depth": 100, "enabled": true
                }),
            ),
            (
                Collection::AgentTarget,
                serde_json::to_value(agent_target(node_did, TARGET, node_did, &binding.agent_did))
                    .unwrap(),
            ),
            (
                Collection::Tools,
                json!({"node_did": node_did, "tools_id": "stub-ids-tools", "agents": {"enabled": true, "target_ids": [TARGET]}}),
            ),
            (
                Collection::AgentContext,
                json!({"node_did": node_did, "context_id": "stub-ids-context", "tools_id": "stub-ids-tools"}),
            ),
            (
                Collection::InferenceProfile,
                json!({"node_did": node_did, "profile_id": "stub-ids-profile", "backend_id": BACKEND_ID, "model_name": MODEL}),
            ),
            (
                Collection::Agent,
                json!({"node_did": node_did, "agent_did": binding.agent_did, "creation_nonce": binding.creation_nonce, "inference_profile_id": "stub-ids-profile", "context_id": "stub-ids-context", "enabled": true}),
            ),
        ],
        "test.stub_ids.configuration",
    )
    .await;
    gents_inference::backends::registry::set_backend_probe_status_as(
        &admin, node_did, BACKEND_ID, "healthy",
    )
    .await
    .expect("record runtime backend health");
    binding.agent_did
}

struct Fixture {
    db: TestStore,
    user: gents_store::identity::KeyIdentity,
    backend: ScriptedBackend,
    agent_did: String,
    agent_access: ConfigAccess,
    _runtime: BootedAgent,
}

impl Fixture {
    async fn start(name: &str, markers: &[&str]) -> Self {
        let backend = ScriptedBackend::builder(MODEL)
            .start()
            .expect("start backend");
        for marker in markers {
            backend.enable_dynamic_followups(marker);
        }
        let db = trial_store(name).await;
        let user = gents_store::test_support::test_identity("stub-ids-user");
        let agent_did = configure_agent(&db, &user, backend.endpoint()).await;
        let identity: Arc<dyn NodeIdentity> = db.node_identity.clone();
        let (running, _agent) = gents::runtime::embedded::boot_runtime(
            &db,
            identity,
            DocumentRuntimeOptions {
                tool_ceiling: ToolCeiling::meta_only(),
                ..Default::default()
            },
        )
        .await
        .expect("boot runtime");
        let agent_access = ConfigAccess::local_as(db.node.clone(), agent_did.parse().unwrap());
        Self {
            db,
            user,
            backend,
            agent_did,
            agent_access,
            _runtime: BootedAgent::from_running(running),
        }
    }

    async fn submit(&self, request_id: &str, content: &str) {
        let access = self.db.client_access(&self.user);
        let request = build_signed_client_request(
            &access,
            RequestSpec::new(
                RequestPurpose::Normal,
                RequestIdentity {
                    request_id: request_id.into(),
                    node_did: self.db.node_identity.did().into(),
                    requester_did: Some(self.user.did().into()),
                    agent_did: self.agent_did.clone(),
                    session_id: SESSION.into(),
                    content: content.into(),
                    execution_origin: ExecutionOrigin::Interactive,
                    created_at: chrono::Utc::now()
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                },
                AgentRequestAdmissionRecord::client(self.user.did()),
            ),
            RequestSigner::Identity(&self.user),
        )
        .await
        .expect("build signed client request");
        submit_client_request(&access, &request)
            .await
            .expect("publish client request");
    }

    /// Model request bodies whose current user input carries `marker`.
    fn bodies(&self, marker: &str) -> Vec<Value> {
        self.backend
            .observed_completion_bodies()
            .into_iter()
            .filter(|body| !is_title_body(body))
            .filter(|body| last_user(body).is_some_and(|text| text.contains(marker)))
            .collect()
    }

    async fn wait_bodies(&self, marker: &str, count: usize) -> Vec<Value> {
        for _ in 0..600 {
            let bodies = self.bodies(marker);
            if bodies.len() >= count {
                return bodies;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "timed out waiting for {count} model requests for {marker}; have {}",
            self.bodies(marker).len()
        );
    }

    fn tool_call(&self, marker: &str, call_id: &str, tool: &str, arguments: &Value) {
        self.backend.enqueue_response(
            marker,
            StreamResponse::streams(
                marker,
                vec![StreamChunk::tool_call(call_id, tool, arguments.to_string())],
            ),
        );
    }

    fn reply(&self, marker: &str, text: &'static str) {
        self.backend
            .enqueue_response(marker, StreamResponse::completes(marker, [text]));
    }

    /// Spare replies, so a background-completion wake whose current input
    /// still carries `marker` never waits for a scripted response.
    fn spare_replies(&self, marker: &str) {
        for _ in 0..4 {
            self.reply(marker, "spare reply");
        }
    }

    async fn rows(&self, session_id: &str) -> Vec<Value> {
        let rows = self
            .agent_access
            .read_data(&format!(
                r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ request_id lifecycle_state }} }}"#,
                escape_graphql_string(session_id)
            ))
            .await;
        rows["AgentRequest"].as_array().cloned().unwrap_or_default()
    }

    async fn state_of(&self, request_id: &str) -> Option<String> {
        let rows = self
            .agent_access
            .read_data(&format!(
                r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ lifecycle_state }} }}"#,
                escape_graphql_string(request_id)
            ))
            .await;
        rows["AgentRequest"][0]["lifecycle_state"]
            .as_str()
            .map(str::to_owned)
    }

    async fn wait_completed(&self, request_id: &str) {
        for _ in 0..600 {
            if self.state_of(request_id).await.as_deref() == Some("completed") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "request {request_id} never completed; now {:?}",
            self.state_of(request_id).await
        );
    }

    /// Every request of `session_id` is terminal.
    async fn wait_idle(&self, session_id: &str) {
        for _ in 0..600 {
            let rows = self.rows(session_id).await;
            if !rows.is_empty()
                && rows.iter().all(|row| {
                    matches!(
                        row["lifecycle_state"].as_str(),
                        Some("completed" | "failed" | "interrupted" | "superseded" | "dead")
                    )
                })
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "session {session_id} never became idle: {:?}",
            self.rows(session_id).await
        );
    }
}

fn is_title_body(body: &Value) -> bool {
    body["messages"][0]["role"] == "system"
        && content_text(&body["messages"][0]).starts_with("Generate concise conversation titles")
}

fn last_user(body: &Value) -> Option<String> {
    body["messages"]
        .as_array()?
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .map(content_text)
}

fn content_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The text of the tool-result block answering `call_id`. A stubbed result
/// reaches the chat-completions wire wrapped as `{"text":"[tool: ...]"}`;
/// the wrapper is removed.
fn tool_block(body: &Value, call_id: &str) -> Option<String> {
    let text = body["messages"]
        .as_array()?
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == call_id)
        .map(content_text)?;
    Some(
        serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|wrapped| wrapped["text"].as_str().map(str::to_owned))
            .filter(|inner| inner.starts_with("[tool: "))
            .unwrap_or(text),
    )
}

/// The recovery call a provider stub shows.
fn stub_recovery_call(stub: &str) -> Option<Value> {
    let (_, call) = stub
        .strip_prefix("[tool: ")?
        .strip_suffix(']')?
        .rsplit_once(" — full output: sessions ")?;
    serde_json::from_str(call).ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_new_ids_survive_into_the_next_request() {
    let fixture = Fixture::start("stub-ids-survive", &[PARENT_ONE, PARENT_TWO, CHILD]).await;
    let agent_tool = gents_protocol::tool_names::AGENT_TOOL_NAME;
    let sessions_tool = gents_protocol::tool_names::SESSION_HISTORY_TOOL_NAME;

    // Step 1: request 1 starts a child with `agent new`; the receipt gives
    // the child's IDs.
    fixture.tool_call(
        PARENT_ONE,
        CALL_NEW,
        agent_tool,
        &json!({"argv": ["new", TARGET], "options": {"prompt": CHILD}}),
    );
    fixture
        .submit(FIRST_REQUEST, &format!("please delegate {PARENT_ONE}"))
        .await;
    let first = fixture.wait_bodies(PARENT_ONE, 2).await;
    let receipt = tool_block(&first[1], CALL_NEW).expect("agent new receipt in request 1");
    let receipt: Value = serde_json::from_str(&receipt).expect("the receipt is JSON");
    let child_session = receipt["session_id"]
        .as_str()
        .expect("receipt session_id")
        .to_owned();
    let child_request = receipt["request_id"]
        .as_str()
        .expect("receipt request_id")
        .to_owned();

    fixture.reply(PARENT_ONE, "parent one done");
    fixture.wait_completed(FIRST_REQUEST).await;
    fixture.spare_replies(PARENT_ONE);
    fixture.wait_bodies(CHILD, 1).await;
    fixture.reply(CHILD, CHILD_REPLY);
    fixture.wait_completed(&child_request).await;
    fixture.spare_replies(CHILD);
    fixture.wait_idle(&child_session).await;
    fixture.wait_idle(SESSION).await;

    // Step 2: request 2 dispatches with request 1 as history.
    fixture
        .submit(SECOND_REQUEST, &format!("later turn {PARENT_TWO}"))
        .await;
    let second = fixture.wait_bodies(PARENT_TWO, 1).await;

    // Step 3: the tool-result block of the `agent new` call, found by its
    // call id, carries both IDs, whole or in a stub.
    let block = tool_block(&second[0], CALL_NEW).expect("agent new block in request 2");
    assert!(
        block.contains(&child_session) && block.contains(&child_request),
        "the agent new block in the next request must carry the child's session_id \
         {child_session} and request_id {child_request}: {block}"
    );

    // Step 4: run the recovery call the stub shows; it returns the call's
    // stored output, which for a background agent call is the child's reply.
    let recovery = stub_recovery_call(&block)
        .unwrap_or_else(|| panic!("with an 8-byte call id the receipt is stubbed: {block}"));
    assert_eq!(
        recovery,
        json!({"argv": ["output"], "options": {"call_id": CALL_NEW}})
    );
    fixture.tool_call(PARENT_TWO, CALL_RECOVER, sessions_tool, &recovery);
    let second = fixture.wait_bodies(PARENT_TWO, 2).await;
    let recovered = tool_block(&second[1], CALL_RECOVER).expect("sessions output result");
    assert!(
        recovered.contains(CHILD_REPLY),
        "the recovery call returns the call's stored output: {recovered}"
    );

    // Step 5: the idle child's `agent sessions` row names the request from
    // step 1 as its latest request.
    fixture.tool_call(
        PARENT_TWO,
        CALL_SESSIONS,
        agent_tool,
        &json!({"argv": ["sessions"]}),
    );
    let second = fixture.wait_bodies(PARENT_TWO, 3).await;
    let listed = tool_block(&second[2], CALL_SESSIONS).expect("agent sessions result");
    let listed: Value = serde_json::from_str(&listed).expect("agent sessions returns JSON");
    // The current request's result may reach the wire wrapped as {"text": ...}.
    let listed = match listed["text"].as_str() {
        Some(inner) if listed.get("sessions").is_none() => {
            serde_json::from_str(inner).expect("wrapped agent sessions JSON")
        }
        _ => listed,
    };
    let row = listed["sessions"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["session_id"] == child_session.as_str())
        })
        .unwrap_or_else(|| panic!("the child is listed: {listed}"));
    assert_eq!(row["status"], "idle", "{row}");
    assert_eq!(row["request_id"], Value::Null, "{row}");
    assert_eq!(row["latest_request_id"], child_request.as_str(), "{row}");
    assert_eq!(row["latest_request_lifecycle_state"], "completed", "{row}");
    fixture.reply(PARENT_TWO, "parent two done");
    fixture.wait_completed(SECOND_REQUEST).await;
    fixture.spare_replies(PARENT_TWO);
}
