use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use gents_observe::client_projection::observe::change_subscription;
use gents_pack::pack::PackChangeError;
use gents_pack::plugin::authority::GrantError;
use gents_protocol::output::MessageRole;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use gents_shell::app::transcript::ChatLine;
use gents_shell::app::App;
use gents_shell::draw::theme::Theme;
use gents_shell::keys::KeySet;
use gents_shell::sample::{MenuId, Opens, RunState, Running, Tone, View};
use gents_shell::source::{
    Change, ChangeKind, Connection, Doc, EditedChoice, Ending, FormError, FormRef, FormValues,
    Input, Intent, Job, JobEnd, MenuAct, MenuRow, PackAct, Prefs, Readiness, Session, Skill,
    Update,
};
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
use gents_store::graphql::escape_graphql_string;
use nuclei::sync::{mpsc, oneshot, watch};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use serde_json::{json, Value};

use super::bang;
#[cfg(unix)]
use super::bang::tests::{Held as HeldPipe, TELLS_ITS_SIGNAL};
use super::source::{self, Opening};
use super::testing::{question, shown_rows, text_message, At};
use super::work::{self, Work};
use crate::commands::config::crud::{
    load_one, query_collection_sorted, MCP_SPEC, SCHEDULE_SPEC, SKILL_SPEC, TRIGGER_SPEC,
};

pub(super) const WAIT: Duration = Duration::from_secs(10);
/// Long enough for a read that would come, short enough to keep a test quick.
const SHORT_WAIT: Duration = Duration::from_secs(1);

/// A root only a read of the whole node reads.
const NODE_READ: &str = "DatastoreToolSurface";

/// The alias only a read of some sessions' scopes posts.
const SCOPE_READ: &str = "node_root";

/// A field only a read of a session's lineage, which reads its subagents, selects.
const LINEAGE_READ: &str = "caused_by_parent_request_doc_id";

/// The fixture runtime the nodes here run as.
pub(super) const OWNER: &str = gents_session::test_support::lineage_fixtures::FIXTURE_DID;

/// The DID a fixture's Agent named `name` takes.
pub(super) fn did(name: &str) -> String {
    gents_host::test_support::fixture_agent_named(name).agent_did
}

/// The key of the fixture's Agent named `name`.
fn agent_identity(name: &str) -> Arc<dyn gents_store::identity::NodeIdentity> {
    gents_store::identity::resolve_agent_identity(
        &gents_session::test_support::lineage_fixtures::fixture_signer(),
        &gents_host::test_support::fixture_agent_named(name),
    )
    .unwrap()
}

pub(super) async fn within<F>(future: F) -> F::Output
where
    F: std::future::Future,
{
    nuclei::time::timeout(WAIT, future)
        .await
        .expect("the shell should have answered by now")
}

pub(super) fn line(text: &str, tone: Tone, item: &str) -> ChatLine {
    ChatLine {
        text: text.to_string(),
        tone,
        item: Some(item.to_string()),
        change: None,
        under: None,
        tool: None,
        request: None,
    }
}

fn blank() -> ChatLine {
    ChatLine {
        text: String::new(),
        tone: Tone::Plain,
        item: None,
        change: None,
        under: None,
        tool: None,
        request: None,
    }
}

/// The User every test shell signs as; its key lives as long as the process.
fn test_user() -> &'static gents_store::identity::KeyIdentity {
    static USER: std::sync::LazyLock<(tempfile::TempDir, gents_store::identity::KeyIdentity)> =
        std::sync::LazyLock::new(|| {
            let keys = tempfile::tempdir().unwrap();
            let user = gents_store::identity::KeyIdentity::load_or_create(
                keys.path().join("user.key"),
                None,
            );
            (keys, user.unwrap())
        });
    &USER.1
}

/// The test User's signed endpoint on `graphql`, as `work_for`'s endpoint signs.
fn user_endpoint(graphql: &str) -> GraphqlEndpoint {
    gents_host::test_support::user_endpoint(graphql, test_user())
}

/// The test User's access for writing fixtures: the same signer, without the signed-create
/// rule that refuses an ordinary mutation.
fn seeding_access(graphql: &str) -> ConfigAccess {
    use gents_store::identity::NodeIdentity as _;
    let user = test_user();
    let endpoint = GraphqlEndpoint::as_principal(graphql, user.did());
    let capability = user.client_signing_capability().unwrap();
    ConfigAccess::Graphql(endpoint.with_client_signing_capability(capability).unwrap())
}

/// `config`'s inference backend and profile, under which each of `agents` runs.
fn chat_config(agents: &[&str]) -> Value {
    let agents: Vec<_> = agents
        .iter()
        .map(|name| {
            let binding = gents_host::test_support::fixture_agent_named(name);
            json!({
                "node_did": OWNER, "agent_did": binding.agent_did,
                "creation_nonce": binding.creation_nonce, "display_name": name,
                "inference_profile_id": "profile",
            })
        })
        .collect();
    json!({
        "node": { "node_did": OWNER },
        "default_agent_selection": { "node_did": OWNER, "default_agent_did": did("a") },
        "inference_backends": [{
            "node_did": OWNER, "backend_id": "backend", "name": "Backend",
            "provider_kind": "OpenAiCompatible", "endpoint": "http://127.0.0.1:1/v1",
            "auth": { "kind": "unauthenticated" },
        }],
        "inference_profiles": [{
            "node_did": OWNER, "profile_id": "profile", "backend_id": "backend",
            "model_name": "model",
        }],
        "agents": agents,
    })
}

/// Publishes the runtime's readiness, with each of `agents` ready and the first its default,
/// as the runtime publishes it: under its Node, which shares it with the Node's household.
async fn publish_ready(access: &ConfigAccess, agents: &[&str]) {
    publish_readiness(access, agents, false).await;
}

/// [`publish_ready`], with the node's request router failed or not (readiness format 4).
async fn publish_readiness(access: &ConfigAccess, agents: &[&str], router_failed: bool) {
    publish_readiness_at(access, agents, router_failed, 1).await;
}

/// [`publish_readiness`] with the router at `router_generation` while the active generation
/// is 1: a router that has not taken on the active generation (yet, or before it failed).
async fn publish_readiness_at(
    access: &ConfigAccess,
    agents: &[&str],
    router_failed: bool,
    router_generation: u64,
) {
    use gents_protocol::node_readiness::{
        AgentReadinessEntry, AgentReadinessState, NodeReadinessProcessState, NodeReadinessSnapshot,
        NODE_READINESS_FORMAT_VERSION,
    };
    let mut entries: Vec<_> = agents
        .iter()
        .map(|name| AgentReadinessEntry {
            agent_did: did(name),
            state: AgentReadinessState::Ready,
            reason: None,
            effective_inference: None,
        })
        .collect();
    entries.sort_by(|left, right| left.agent_did.cmp(&right.agent_did));
    let snapshot = NodeReadinessSnapshot {
        format_version: NODE_READINESS_FORMAT_VERSION,
        process_state: NodeReadinessProcessState::Ready,
        active_generation: 1,
        router_generation,
        default_agent_did: did(agents[0]),
        agents: entries,
        router_failed,
    };
    let snapshot = escape_graphql_string(&serde_json::to_string(&snapshot).unwrap());
    let read = format!(r#"{{ Node(filter: {{ node_did: {{ _eq: "{OWNER}" }} }}) {{ _docID }} }}"#);
    let nodes = access.execute(&read).await.unwrap();
    let parent = nodes["data"]["Node"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_string();
    let mutation = format!(
        r#"mutation {{ create_NodeReadiness(input: {{ node_did: "{OWNER}", node_doc_id: "{parent}", parent_linked: true, snapshot_json: "{snapshot}", updated_at: "2026-11-05T12:00:00Z" }}) {{ _docID }} }}"#
    );
    let created = access
        .transact_write("test.readiness", |txn| {
            let mutation = &mutation;
            Box::pin(async move { txn.execute(mutation).await })
        })
        .await
        .unwrap();
    let doc = gents_protocol::graphql::extract_mutation_doc_id(&created, "NodeReadiness").unwrap();
    let linked =
        access.add_resource_relationship("NodeReadiness", &doc, "parent", "nodes", &parent);
    linked.await.unwrap();
}

/// A node whose runtime is the fixture signer, served as a home serves it. The test User owns
/// its household, writes its config and, standing in for the runtime, its chat documents: the
/// User reads its own documents as it reads those the runtime shares with it.
pub(super) struct ChatNode {
    /// Kept serving while the test reads it.
    _node: Arc<defra_node::Node>,
    pub(super) graphql: String,
    written: std::sync::atomic::AtomicU32,
}

impl ChatNode {
    /// Agents `a` and `b`, both ready, `a` the default, and `researcher`, which only agents
    /// start sessions on.
    pub(super) async fn new() -> ChatNode {
        Self::with_agents(&["a", "b", "researcher"], &["a", "b"]).await
    }

    /// The `agents` of the config, of which `ready` are ready.
    async fn with_agents(agents: &[&str], ready: &[&str]) -> ChatNode {
        use gents_documents::apply_desired_state_plan;
        use gents_documents::DesiredStateApplyPlan;
        use gents_store::identity::NodeIdentity as _;
        let runtime = gents_session::test_support::lineage_fixtures::fixture_signer();
        let builder = gents_host::test_support::fixture_node_builder();
        let (node, graphql) =
            gents_host::test_support::served_runtime_node(builder, Arc::new(runtime)).await;
        gents_store::schema::ensure_runtime_schemas(&node)
            .await
            .unwrap();
        let as_runtime = ConfigAccess::local_as(node.clone(), ::identity::Did::new(OWNER).unwrap());
        let owner = ::identity::Did::new(test_user().did()).unwrap();
        let granted = gents_store::identity::GrantSet::HouseholdOwner.grant(&as_runtime, &owner);
        granted.await.unwrap();
        let config: gents_documents::NodeExportConfig =
            serde_json::from_value(chat_config(agents)).unwrap();
        let plan = DesiredStateApplyPlan::from_node_export_config(&config).unwrap();
        let user = ConfigAccess::Graphql(user_endpoint(&graphql));
        user.transact_write("test.chat_node.config", |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
        if !ready.is_empty() {
            publish_ready(&seeding_access(&graphql), ready).await;
        }
        ChatNode {
            _node: node,
            graphql,
            written: Default::default(),
        }
    }

    pub(super) fn work(&self) -> Work {
        Work {
            endpoint: user_endpoint(&self.graphql),
            home: std::path::PathBuf::new(),
        }
    }

    /// The test User's access, which writes the runtime's documents here.
    pub(super) fn access(&self) -> ConfigAccess {
        seeding_access(&self.graphql)
    }

    /// Runs `request` as the test User, and returns its data.
    pub(super) async fn run(&self, request: &str) -> Value {
        let access = self.access();
        let answered = match request.trim_start().starts_with("mutation") {
            true => {
                let written = access.transact_write("test.chat_node", |txn| {
                    Box::pin(async move {
                        txn.execute(
                            &gents_store::test_support::filed_rows_in_txn(txn, request).await,
                        )
                        .await
                    })
                });
                written.await
            }
            false => access.execute(request).await,
        };
        let answered = answered.unwrap_or_else(|error| panic!("{request}: {error:#}"));
        answered["data"].clone()
    }

    /// Creates the one document `mutation` with `variables` makes, and returns its id.
    async fn create(&self, mutation: &str, variables: Value, collection: &str) -> String {
        let answered = self
            .access()
            .transact_write("test.chat_node.create", |txn| {
                let (mutation, variables) = (mutation, &variables);
                Box::pin(async move {
                    let mut variables = variables.clone();
                    if let Some(input) = variables.get_mut("input") {
                        *input = gents_store::test_support::filed_input_in_txn(
                            txn,
                            collection,
                            input.take(),
                        )
                        .await;
                    }
                    txn.execute_with_variables(
                        &gents_store::test_support::filed_rows_in_txn(txn, mutation).await,
                        &variables,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        gents_protocol::graphql::extract_mutation_doc_id(&answered, collection).unwrap()
    }

    async fn segment(&self, segment: &gents_protocol::output::OutputSegment) -> String {
        use gents_protocol::output::rows::{
            output_segment_create_variables, CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
        };
        let variables = output_segment_create_variables(segment).unwrap();
        let mutation = CREATE_AGENT_OUTPUT_SEGMENT_MUTATION;
        self.create(mutation, variables, "AgentOutputSegment").await
    }

    async fn header(&self, header: &gents_protocol::output::TranscriptMessage) -> String {
        use gents_protocol::output::rows::{
            transcript_message_create_variables, CREATE_AGENT_MESSAGE_MUTATION,
        };
        let variables = transcript_message_create_variables(header).unwrap();
        self.create(CREATE_AGENT_MESSAGE_MUTATION, variables, "AgentMessage")
            .await
    }

    /// A time after every document written before it, so the newest reads last.
    fn next_at(&self) -> String {
        let n = self
            .written
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-05T12:00:00Z").unwrap();
        let at = at + chrono::Duration::seconds(i64::from(n));
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }

    /// The runtime's session `id`, on `agent`.
    pub(super) async fn session(&self, id: &str, agent: &str) {
        let (id, agent) = (escape_graphql_string(id), did(agent));
        let at = self.next_at();
        let doc = self
            .create(
                "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                serde_json::json!({"input": {"session_id": id, "node_did": OWNER, "requester_did": OWNER, "agent_did": agent, "created_at": at}}),
                "AgentSession",
            )
            .await;
        self.run(&format!(
            r#"mutation {{ create_AgentSessionInterrupt(input: {{ session_doc_id: "{doc}", session_id: "{id}", node_did: "{OWNER}", generation: 0 }}) {{ _docID }} }}"#
        ))
        .await;
    }

    /// Whether the session's interrupt passed the generation the request
    /// `id` recorded.
    pub(super) async fn interrupted(&self, id: &str) -> bool {
        let row = self.request_row(id).await;
        let marker = self
            .run(&format!(
                r#"{{ AgentSessionInterrupt(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ generation }} }}"#,
                escape_graphql_string(row.session_id.as_deref().unwrap())
            ))
            .await;
        let current = marker["AgentSessionInterrupt"][0]["generation"]
            .as_i64()
            .unwrap();
        row.interrupt_generation
            .is_some_and(|recorded| recorded < current)
    }

    /// Publishes `session`'s Goal state as its Agent's runtime does, without which a client
    /// refuses a send into an existing session.
    async fn publish_goal(&self, session: &str) {
        use gents_store::identity::NodeIdentity;
        let runtime = gents_session::test_support::lineage_fixtures::fixture_signer();
        let binding = gents_host::test_support::fixture_agent_named("a");
        let agent = gents_store::identity::resolve_agent_identity(&runtime, &binding).unwrap();
        let runtime: Arc<dyn NodeIdentity> = Arc::new(runtime);
        // The grant the runtime projects from each live Agent document.
        let owner = ::identity::Did::new(OWNER).unwrap();
        let as_runtime = ConfigAccess::local_as(self._node.clone(), owner);
        let did = ::identity::Did::new(agent.did()).unwrap();
        let baseline = gents_store::identity::GrantSet::AgentBaseline;
        baseline.grant(&as_runtime, &did).await.unwrap();
        let held = format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}) {{ _docID }} AgentSession(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ _docID }} }}"#,
            agent.did()
        );
        let held = self.run(&held).await;
        let agent_doc = held["Agent"][0]["_docID"].as_str().unwrap();
        let session_doc = held["AgentSession"][0]["_docID"].as_str().unwrap();
        self.access()
            .transact_write("test.chat_node.session_access", |txn| {
                let did = &did;
                Box::pin(async move {
                    txn.add_resource_relationship(
                        "AgentSession",
                        session_doc,
                        "parent",
                        "agents",
                        agent_doc,
                    )
                    .await?;
                    txn.add_actor_relationship("AgentSession", session_doc, "working_agent", did)
                        .await
                })
            })
            .await
            .unwrap();
        self.run(&format!(
            r#"mutation {{ update_AgentSession(docID: "{session_doc}", input: {{ relationships_pending: false }}) {{ _docID }} }}"#
        ))
        .await;
        gents_observe::goal::project_session_goal(
            &self._node,
            &runtime,
            &agent,
            session,
            Some(OWNER),
        )
        .await
        .unwrap();
    }

    /// The runtime's request `id` in `session`, in `state`, on agent `a`.
    pub(super) async fn request(&self, session: &str, id: &str, state: &str) -> AgentRequestRow {
        self.request_with(session, id, state, r#"content: "work""#)
            .await
    }

    /// [`ChatNode::request`] with `fields`, its content among them.
    async fn request_with(
        &self,
        session: &str,
        id: &str,
        state: &str,
        fields: &str,
    ) -> AgentRequestRow {
        let at = self.next_at();
        let agent = did("a");
        let requester = self.opened_by(session).await;
        self.run(&format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "{id}", purpose: "normal", node_did: "{OWNER}", requester_did: "{requester}", agent_did: "{agent}", session_id: "{session}", {fields}, lifecycle_state: "{state}", interrupt_generation: 0, execution_generation: "g-{id}", execution_lease_secs: 300, execution_lease_expires_at: "2126-01-01T00:00:00Z", created_at: "{at}" }}) {{ _docID }} }}"#
        ))
        .await;
        self.request_row(id).await
    }

    /// Who opened `session`, which its requests come from; the runtime when no such session is
    /// written yet.
    async fn opened_by(&self, session: &str) -> String {
        let session = escape_graphql_string(session);
        let rows = self
            .run(&format!(
                r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ requester_did }} }}"#
            ))
            .await;
        rows["AgentSession"][0]["requester_did"]
            .as_str()
            .unwrap_or(OWNER)
            .to_string()
    }

    pub(super) async fn request_row(&self, id: &str) -> AgentRequestRow {
        let filter = format!(r#"request_id: {{ _eq: "{}" }}"#, escape_graphql_string(id));
        let mut rows = self.requests(&filter).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.remove(0)
    }

    /// The requests `filter` picks.
    async fn requests(&self, filter: &str) -> Vec<AgentRequestRow> {
        let fields = "_docID request_id node_did requester_did agent_did session_id content input lifecycle_state interrupt_generation";
        let rows = self
            .run(&format!(
                "{{ AgentRequest(filter: {{ {filter} }}) {{ {fields} }} }}"
            ))
            .await;
        serde_json::from_value(rows["AgentRequest"].clone()).unwrap()
    }

    /// Sets `fields` on the request, as its runtime's lifecycle does.
    pub(super) async fn update(&self, request: &AgentRequestRow, fields: &str) {
        let doc = escape_graphql_string(request.doc_id.as_deref().unwrap());
        self.run(&format!(
            r#"mutation {{ update_AgentRequest(docID: "{doc}", input: {{ {fields} }}) {{ _docID }} }}"#
        ))
        .await;
    }

    /// Where `request`'s output is written.
    pub(super) fn at(request: &AgentRequestRow) -> At {
        At {
            node: OWNER.to_string(),
            session: request.session_id.clone().unwrap(),
            requester: request.requester_did.clone(),
            request: request.doc_id.clone().unwrap(),
            generation: format!("g-{}", request.request_id),
        }
    }

    /// A published text message of `request` at `sequence`.
    pub(super) async fn text(
        &self,
        request: &AgentRequestRow,
        sequence: u32,
        role: MessageRole,
        text: &str,
    ) {
        let at = Self::at(request);
        let (segment, _) = text_message(&at, sequence, role, text, "");
        let close = self.segment(&segment).await;
        let (_, header) = text_message(&at, sequence, role, text, &close);
        self.header(&header).await;
    }

    /// The running turn's next flush of its reply, `ordinal` counting from 0.
    pub(super) async fn flush(&self, request: &AgentRequestRow, ordinal: u32, text: &str) {
        use gents_protocol::output::{SegmentRun, StreamDeclaration, StreamPayload};
        let at = Self::at(request);
        let declaration = (ordinal == 0).then_some(StreamDeclaration {
            block_index: 0,
            part_index: 0,
            payload: StreamPayload::Text,
        });
        let segment = gents_protocol::output::OutputSegment {
            ordinal: Some(ordinal),
            runs: vec![SegmentRun {
                stream: 0,
                bytes: u32::try_from(text.len()).unwrap(),
                declaration,
            }],
            close: None,
            ..super::testing::closed(
                &at,
                super::testing::turn_source(0),
                super::testing::execution(&at),
                StreamPayload::Text,
                text,
            )
        };
        self.segment(&segment).await;
    }

    /// A call of `tool` with `arguments` at `sequence`, in `state`, delivered `result` at the
    /// next sequence. Returns the call's document.
    pub(super) async fn tool(
        &self,
        request: &AgentRequestRow,
        sequence: u32,
        tool: &str,
        arguments: Value,
        state: &str,
        result: Option<&str>,
    ) -> String {
        use super::testing::{closed, execution, header, presented, turn_source};
        use gents_protocol::output::{
            MessageBlock, MessagePublication, OutputSource, OutputWriter, StreamPayload,
            ToolResultPart,
        };
        let at = Self::at(request);
        let call = format!("call-{sequence}");
        let (doc, request_id) = (escape_graphql_string(&at.request), &request.request_id);
        let started = self.next_at();
        let requester = at.requester.as_deref().map(escape_graphql_string);
        let requester = requester.map_or("null".to_string(), |did| format!(r#""{did}""#));
        let mutation = format!(
            r#"mutation {{ create_AgentToolCall(input: {{ tool_call_key: "{doc}:{call}", request_id: "{request_id}", request_doc_id: "{doc}", node_did: "{OWNER}", requester_did: {requester}, session_id: "{}", tool_call_id: "{call}", tool_name: "{tool}", message_sequence: {sequence}, lifecycle_state: "{state}", started_at: "{started}" }}) {{ _docID }} }}"#,
            escape_graphql_string(&at.session),
        );
        let tool_doc = self.create(&mutation, json!({}), "AgentToolCall").await;
        let payload = StreamPayload::ToolArguments {
            id: call.clone(),
            call_id: None,
            name: tool.to_string(),
        };
        let source = turn_source(sequence);
        let arguments = arguments.to_string();
        let segment = closed(&at, source, execution(&at), payload, &arguments);
        let close = self.segment(&segment).await;
        let block = MessageBlock::ToolCall {
            tool_call_doc_id: tool_doc.clone(),
            id: call.clone(),
            call_id: None,
            name: tool.to_string(),
            arguments: presented(&close).output,
            signature: None,
            additional_params: None,
        };
        let publication = MessagePublication::RequestExecution {
            execution_generation: at.generation.clone(),
        };
        let key = format!("accepted:{}:{sequence}", at.request);
        let role = MessageRole::Assistant;
        self.header(&header(&at, &key, sequence, role, publication, vec![block]))
            .await;
        let Some(result) = result else {
            return tool_doc;
        };
        let source = OutputSource::ToolCall {
            tool_call_doc_id: tool_doc.clone(),
        };
        let writer = OutputWriter::ToolExecution {
            tool_call_doc_id: tool_doc.clone(),
        };
        let segment = closed(&at, source, writer, StreamPayload::ToolOutput, result);
        let close = self.segment(&segment).await;
        let block = MessageBlock::ToolResult {
            tool_call_doc_id: tool_doc.clone(),
            id: call.clone(),
            call_id: None,
            parts: vec![ToolResultPart::Text {
                text: presented(&close),
            }],
        };
        let publication = MessagePublication::ToolDelivery {
            tool_call_doc_id: tool_doc.clone(),
        };
        let key = format!("delivery:{}:{call}", at.request);
        let (next, role) = (sequence + 1, MessageRole::User);
        self.header(&header(&at, &key, next, role, publication, vec![block]))
            .await;
        tool_doc
    }

    /// `agent`'s session `child`, started by `request` of its parent as `agent_new` starts one:
    /// its opening request names the parent's, and the parent's Agent signs its receipt.
    pub(super) async fn child(&self, request: &AgentRequestRow, child: &str, agent: &str) {
        use gents_protocol::session::{
            SessionCreationCause, SessionCreationReceipt, SessionCreationStarter,
            SessionProvenance, SessionReference,
        };
        let parent = request.doc_id.clone().unwrap();
        // `agent_new` records the call that started it beside the request.
        let caused = format!(
            r#"caused_by_parent_request_doc_id: "{}", caused_by_parent_tool_call_doc_id: "fixture-call", content: "{child} job""#,
            escape_graphql_string(&parent)
        );
        let starter = agent_identity("a");
        let source = SessionReference {
            node_did: OWNER.to_string(),
            session_id: request.session_id.clone().unwrap(),
            requester_did: Some(OWNER.to_string()),
        };
        let mut session =
            gents_session::test_support::lineage_fixtures::fixture_session(OWNER, child);
        session.agent_did = did(agent);
        session.requester_did = Some(starter.did().to_string());
        session.created_at = self.next_at();
        let mut provenance = SessionProvenance {
            parent_request_doc_id: Some(parent.clone()),
            started_by: Some(source.clone()),
            ..Default::default()
        };
        session.provenance = Some(provenance.clone());
        let mut input = serde_json::to_value(&session).unwrap();
        input["started_by_node_did"] = source.node_did.clone().into();
        input["started_by_session_id"] = source.session_id.clone().into();
        let mutation = "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }";
        let doc = self
            .create(mutation, json!({ "input": input }), "AgentSession")
            .await;
        let id = format!("{child}-r1");
        let opening = self.request_with(child, &id, "completed", &caused).await;
        let opened = opening.doc_id.clone().unwrap();
        provenance.opening_request_doc_id = Some(opened.clone());
        let mut receipt = SessionCreationReceipt {
            node_did: OWNER.to_string(),
            session_id: child.to_string(),
            session_doc_id: doc.clone(),
            requester_did: session.requester_did.clone(),
            agent_did: session.agent_did.clone(),
            opening_request_doc_id: opened,
            cause: SessionCreationCause::AgentNew,
            cause_binding: "fixture-call".to_string(),
            starter: Some(SessionCreationStarter {
                source,
                parent_request_doc_id: parent,
            }),
            signature: Vec::new(),
        };
        receipt.signature = starter.sign(&receipt.signing_payload()).await.unwrap();
        provenance.creation_receipt = Some(receipt);
        let input = json!({ "provenance": provenance });
        let input = gents_protocol::graphql::graphql_input_literal(&input).unwrap();
        let doc = escape_graphql_string(&doc);
        self.run(&format!(
            r#"mutation {{ update_AgentSession(docID: "{doc}", input: {input}) {{ _docID }} }}"#
        ))
        .await;
    }
}

/// Answers a GraphQL query, given its text; `None` lets it reach the node.
type Script = Box<dyn Fn(&str) -> Option<Value> + Send + Sync>;
type Chunks = mpsc::UnboundedSender<Result<Bytes, std::io::Error>>;

struct Shared {
    script: Script,
    /// The node every request the script does not answer reaches.
    upstream: String,
    client: net::http::Client,
    /// Every GraphQL document posted, subscriptions included, in order.
    queries: watch::Sender<Vec<String>>,
    /// The open subscriptions' documents and event streams.
    streams: Mutex<Vec<(String, Chunks)>>,
    /// While true, every query the script answers waits before it is answered.
    held: watch::Sender<bool>,
    /// While true, every read of the whole node waits before it is answered.
    node_reads_held: watch::Sender<bool>,
    /// Answers the test holds: each the answer to the next query posted that contains its text.
    held_answers: Mutex<Vec<(&'static str, Holding)>>,
    /// The subscriptions to refuse, each the next one of its document.
    refused: Mutex<Vec<String>>,
}

/// The server's side of a held answer: it says when the answer is read, then waits.
type Holding = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// An answer the fake holds until this drops.
struct HeldAnswer {
    answered: oneshot::Receiver<()>,
    _release: oneshot::Sender<()>,
}

impl HeldAnswer {
    /// Returns once the held query has read the node.
    async fn answered(&mut self) {
        within(&mut self.answered).await.unwrap();
    }
}

/// A node's GraphQL as the shell reaches it, with each subscription held here, so a test sends
/// its events, and each query the script answers answered here. Every other request reaches
/// the node unchanged, its signature with it.
pub(super) struct FakeGraphql {
    shared: Arc<Shared>,
    graphql: String,
    pub(super) node: ChatNode,
}

impl FakeGraphql {
    pub(super) async fn start<G>(node: ChatNode, script: G) -> FakeGraphql
    where
        G: Fn(&str) -> Option<Value> + Send + Sync + 'static,
    {
        let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
        let authority = addr.to_string();
        let upstream = node.graphql.strip_suffix("/api/v0/graphql").unwrap();
        let shared = Arc::new(Shared {
            script: Box::new(script),
            upstream: upstream.to_string(),
            client: net::http::Client::new(gents_store::test_support::test_edge()),
            queries: watch::channel(Vec::new()).0,
            streams: Mutex::default(),
            refused: Mutex::default(),
            held: watch::channel(false).0,
            node_reads_held: watch::channel(false).0,
            held_answers: Mutex::default(),
        });
        let app = Router::new().fallback(serve).with_state(shared.clone());
        gents_store::test_support::spawn_test_router_on(listener, app).detach();
        let graphql = format!("http://{authority}/api/v0/graphql");
        FakeGraphql {
            shared,
            graphql,
            node,
        }
    }

    pub(super) fn work(&self) -> Work {
        Work {
            endpoint: user_endpoint(&self.graphql),
            home: std::path::PathBuf::new(),
        }
    }

    /// Refuses the next subscription to `collection` of the chat.
    fn refuse_chat(&self, collection: &str) {
        let document = change_subscription(collection, Some(OWNER));
        self.shared.refused.lock().unwrap().push(document);
    }

    pub(super) fn queries(&self) -> Vec<String> {
        self.shared.queries.borrow().clone()
    }

    /// How many times `document` was subscribed.
    fn subscribed(&self, document: &str) -> usize {
        let queries = self.queries();
        queries.iter().filter(|query| *query == document).count()
    }

    /// Returns once `count` posted GraphQL documents contain `text`.
    async fn posted(&self, text: &str, count: usize) {
        let mut queries = self.shared.queries.subscribe();
        let text = without_whitespace(text);
        let found = |queries: &Vec<String>| {
            queries
                .iter()
                .filter(|query| without_whitespace(query).contains(&text))
                .count()
        };
        within(queries.wait_for(|queries| found(queries) >= count))
            .await
            .expect("the fake keeps its queries");
    }

    /// One `next` event on each open tool-call subscription, as a tool call's commit sends.
    fn changed(&self) {
        self.next_event(source::WATCHED, "AgentToolCall");
    }

    /// One `next` event on the chat's subscription to `collection`.
    fn chat_changed(&self, collection: &str) {
        self.next_event(&change_subscription(collection, Some(OWNER)), collection);
    }

    /// One `next` event on the chat's subscription to `collection` that names the scope of
    /// `session`, as a session's or an untriggered request's change does.
    fn scope_changed(&self, collection: &str, session: &str, requester: &str) {
        let row = json!({
            "_docID": "bae-1", "_deleted": false, "session_id": session, "requester_did": requester,
        });
        let document = change_subscription(collection, Some(OWNER));
        self.send_next(&document, collection, row);
    }

    fn next_event(&self, document: &str, collection: &str) {
        self.send_next(document, collection, json!({"_docID": "bae-1"}));
    }

    fn send_next(&self, document: &str, collection: &str, row: Value) {
        let mut data = serde_json::Map::new();
        data.insert(collection.to_string(), json!([row]));
        let event = format!("event: next\ndata: {}\n\n", json!({ "data": data }));
        let streams = self.shared.streams.lock().unwrap();
        // A replaced subscription's stream stays listed after the shell closed it.
        let open = |(query, stream): &&(String, Chunks)| query == document && !stream.is_closed();
        for (_, stream) in streams.iter().filter(open) {
            // The shell may close it between the filter and the send.
            let _ = stream.send(Ok(Bytes::from(event.clone())));
        }
    }

    /// Holds every read of the whole node until `hold_node_reads(false)`, as a node with many
    /// sessions would, and answers every other request.
    fn hold_node_reads(&self, held: bool) {
        self.shared.node_reads_held.send_replace(held);
    }

    /// Holds the answer to the next query posted that contains `text`, read from the node when
    /// it was posted, until the returned hold drops, as one slow read would.
    fn hold_answer(&self, text: &'static str) -> HeldAnswer {
        let (answer, answered) = oneshot::channel();
        let (release, held) = oneshot::channel();
        let holding = (text, (answer, held));
        self.shared.held_answers.lock().unwrap().push(holding);
        HeldAnswer {
            answered,
            _release: release,
        }
    }

    /// The reads of the whole node posted so far.
    fn node_reads(&self) -> usize {
        self.reads(NODE_READ)
    }

    /// The queries posted so far that contain `text`.
    fn reads(&self, text: &str) -> usize {
        let queries = self.queries();
        queries.iter().filter(|query| query.contains(text)).count()
    }

    /// Holds every scripted answer until `hold(false)`, as a slow node would.
    fn hold(&self, held: bool) {
        self.shared.held.send_replace(held);
    }

    /// Closes the subscriptions `ended` picks, as a node whose event bus stops does.
    fn end_streams<F>(&self, ended: F)
    where
        F: Fn(&str) -> bool,
    {
        let mut streams = self.shared.streams.lock().unwrap();
        streams.retain(|(query, _)| !ended(query));
    }

    /// Breaks the subscriptions `broken` picks mid-stream, as a node that died would.
    fn break_streams<F>(&self, broken: F)
    where
        F: Fn(&str) -> bool,
    {
        let streams = self.shared.streams.lock().unwrap();
        for (_, stream) in streams.iter().filter(|(query, _)| broken(query)) {
            let reset = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset by peer");
            let _ = stream.send(Err(reset));
        }
    }
}

fn is_chat(document: &str) -> bool {
    source::CHAT
        .iter()
        .any(|collection| document == change_subscription(collection, Some(OWNER)))
}

async fn serve(State(shared): State<Arc<Shared>>, request: axum::extract::Request) -> Response {
    use axum::extract::FromRequestParts as _;
    let (mut parts, body) = request.into_parts();
    // A client-signed write holds its signing conversation with the node.
    if parts.headers.contains_key(header::UPGRADE) {
        let upgrade = gents_store::ws::WsUpgrade::from_request_parts(&mut parts, &());
        let upgrade = upgrade.await.unwrap();
        let upstream = shared.upstream.replacen("http://", "ws://", 1);
        return upgrade.on_upgrade(move |socket| {
            gents_host::test_support::pipe_websocket(socket, upstream, parts)
        });
    }
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    if parts.uri == "/status" {
        if let Some(answer) = (shared.script)("/status") {
            return Json(answer).into_response();
        }
    }
    let mut held_answer = None;
    if parts.uri.path() == "/api/v0/graphql" {
        let posted: Value = serde_json::from_slice(&body).unwrap_or_default();
        let query = posted_query(&posted);
        shared
            .queries
            .send_modify(|queries| queries.push(query.clone()));
        let accept = parts.headers.get(header::ACCEPT);
        if accept.is_some_and(|accept| accept == "text/event-stream") {
            let mut refused = shared.refused.lock().unwrap();
            if let Some(at) = refused.iter().position(|document| *document == query) {
                refused.remove(at);
                return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            drop(refused);
            let (chunks, sent) = mpsc::unbounded_channel();
            shared.streams.lock().unwrap().push((query, chunks));
            let events = futures_util::stream::unfold(sent, |mut sent| async move {
                sent.recv().await.map(|chunk| (chunk, sent))
            });
            let body = Body::from_stream(events);
            return ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response();
        }
        held_answer = {
            let mut held = shared.held_answers.lock().unwrap();
            let at = held.iter().position(|(text, _)| query.contains(text));
            at.map(|at| held.remove(at).1)
        };
        if query.contains(NODE_READ) {
            let mut held = shared.node_reads_held.subscribe();
            let _ = held.wait_for(|held| !held).await;
        }
        if let Some(answer) = (shared.script)(&query) {
            let mut held = shared.held.subscribe();
            let _ = held.wait_for(|held| !held).await;
            return Json(answer).into_response();
        }
    }
    let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
    let method = net::http::Method::from_bytes(parts.method.as_str().as_bytes()).unwrap();
    let mut outbound = shared
        .client
        .request(method, format!("{}{path}", shared.upstream));
    // The signed authorization binds the request's authority, so the client's Host goes along.
    for (name, value) in &parts.headers {
        if name != header::CONTENT_LENGTH {
            outbound = outbound.header(name.as_str(), value.as_bytes());
        }
    }
    let answer = outbound.body(body).send().await.unwrap();
    let status = axum::http::StatusCode::from_u16(answer.status().as_u16()).unwrap();
    let kind = answer.headers().get("content-type").cloned();
    let bytes = answer.bytes().await.unwrap();
    if let Some((answered, held)) = held_answer {
        let _ = answered.send(());
        let _ = held.await;
    }
    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = status;
    if let Some(kind) = kind.and_then(|kind| header::HeaderValue::from_bytes(kind.as_bytes()).ok())
    {
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
    }
    response
}

/// The source on the test runtime, fed and read as the shell would.
struct Shell {
    intents: mpsc::UnboundedSender<Intent>,
    updates: Arc<Mutex<std::sync::mpsc::Receiver<Input>>>,
    source: nuclei::Task<Option<gents_shell::source::NodeRef>>,
    /// The home of a shell opened without one, whose approval queue it follows.
    _home: Option<tempfile::TempDir>,
}

/// What `gents` opens the shell with, beside its work.
#[derive(Default)]
struct Launch<'a> {
    /// The node the run is on, when not the fixture runtime's.
    node: Option<&'a str>,
    /// The run is on another computer's node.
    remote: bool,
    agent: Option<&'a str>,
    prompt: Option<&'a str>,
    session: Option<&'a str>,
    unrestricted_agent: Option<&'a str>,
    tree: Option<std::path::PathBuf>,
    /// The start folder messages name.
    folder: Option<&'a str>,
    home: Option<std::path::PathBuf>,
    groups: bang::Groups,
}

fn open_shell(work: Work) -> Shell {
    open_shell_with(Ok(work), Launch::default())
}

fn open_shell_with(work: Result<Work, String>, launch: Launch) -> Shell {
    let runtime = gents_store::test_support::test_edge();
    let (intents, intended) = mpsc::unbounded_channel();
    let (sender, updates) = std::sync::mpsc::channel();
    let worked = work.as_ref().ok().map(|work| work.home.clone());
    let named = launch.home.or(worked);
    let named = named.filter(|home| !home.as_os_str().is_empty());
    let own = named.is_none().then(|| tempfile::tempdir().unwrap());
    let home = named.unwrap_or_else(|| own.as_ref().unwrap().path().to_path_buf());
    let fixture = gents_shell::source::NodeRef {
        did: launch.node.unwrap_or(OWNER).to_string(),
        name: "fixture".to_string(),
        local: !launch.remote,
    };
    let opening = Opening {
        node: fixture.clone(),
        local: fixture,
        agent: launch.agent.map(str::to_string),
        prompt: launch.prompt.map(str::to_string),
        session: launch.session.map(str::to_string),
        unrestricted_agent: launch.unrestricted_agent.map(str::to_string),
        work,
        home,
        tree: launch.tree,
        launch: launch.folder.map(str::to_string),
        groups: launch.groups,
    };
    let source = nuclei::spawn(async move {
        let mut intended = intended;
        source::run(opening, &mut intended, sender, runtime).await
    });
    Shell {
        intents,
        updates: Arc::new(Mutex::new(updates)),
        source,
        _home: own,
    }
}

impl Shell {
    /// Ends the source and waits for everything it started: a node shut down under one of its
    /// subscriptions or reads waits out its whole request drain timeout.
    async fn close(self) {
        let Shell {
            intents, source, ..
        } = self;
        drop(intents);
        let _ = source.await;
    }

    async fn next(&self) -> Update {
        let updates = self.updates.clone();
        let input =
            nuclei::task::spawn_blocking(move || updates.lock().unwrap().recv_timeout(WAIT))
                .await
                .expect("the source should have sent an update by now");
        match input {
            Input::Runtime(update) => update,
            other => panic!("{other:?}"),
        }
    }

    /// Whether nothing more is told within `SHORT_WAIT`.
    async fn quiet(&self) -> Option<Update> {
        let updates = self.updates.clone();
        let input =
            nuclei::task::spawn_blocking(move || updates.lock().unwrap().recv_timeout(SHORT_WAIT))
                .await;
        input.ok().map(|input| match input {
            Input::Runtime(update) => update,
            other => panic!("{other:?}"),
        })
    }

    /// Reads `Agents`, `Ready`, the first session list, then the first jobs and
    /// background calls.
    async fn ready(&self) -> Vec<Session> {
        let sessions = self.opened().await;
        let update = self.next().await;
        assert!(matches!(update, Update::Jobs { .. }), "{update:?}");
        let update = self.next().await;
        assert!(matches!(update, Update::Background { .. }), "{update:?}");
        sessions
    }

    /// Reads startup on a tool root checked out on `trunk`, whose branch is read beside
    /// startup and so lands anywhere after `Ready`.
    async fn ready_on_trunk(&self) {
        let branch = Update::Branch("trunk".to_string());
        let startup = self
            .until(|update| matches!(update, Update::Background { .. }))
            .await;
        if !startup.contains(&branch) {
            self.until(|update| *update == branch).await;
        }
    }

    /// Reads `Agents`, `Ready` and the first session list.
    async fn opened(&self) -> Vec<Session> {
        self.opened_as(&[&did("a"), &did("b")]).await
    }

    /// [`Shell::opened`], on a node whose ready agents are `ids`.
    async fn opened_as(&self, ids: &[&str]) -> Vec<Session> {
        let update = self.next().await;
        let Update::Agents(agents) = update else {
            panic!("{update:?}");
        };
        let ready = agents
            .iter()
            .filter(|agent| agent.ready == Readiness::Ready);
        let shown: Vec<_> = ready.map(|agent| agent.id.as_str()).collect();
        assert_eq!(shown, ids);
        assert_eq!(self.next().await, Update::Connection(Connection::Ready));
        let update = self.next().await;
        let Update::Sessions(sessions) = update else {
            panic!("{update:?}");
        };
        sessions
    }

    /// Reads updates through the first that `wanted` matches, and returns them.
    async fn until<F>(&self, wanted: F) -> Vec<Update>
    where
        F: Fn(&Update) -> bool,
    {
        let mut read = Vec::new();
        loop {
            let update = self.next().await;
            let done = wanted(&update);
            read.push(update);
            if done {
                return read;
            }
        }
    }

    fn intend(&self, intent: Intent) {
        self.intents.send(intent).unwrap();
    }

    /// Applies each update to `app` through the first that matches `last`, and returns them.
    async fn apply_through<F>(&self, app: &mut App, last: F) -> Vec<Update>
    where
        F: Fn(&Update) -> bool,
    {
        let mut applied = Vec::new();
        loop {
            let update = self.next().await;
            app.apply(update.clone());
            let done = last(&update);
            applied.push(update);
            if done {
                return applied;
            }
        }
    }
}

/// The shell's UI on the source, and what it intends.
fn connected_app() -> (App, std::sync::mpsc::Receiver<Intent>) {
    connected_app_with(KeySet::Vim)
}

fn connected_app_with(set: KeySet) -> (App, std::sync::mpsc::Receiver<Intent>) {
    let (intents, intended) = std::sync::mpsc::channel();
    (App::connected(set, 120, 36, intents), intended)
}

fn is_begin(update: &Update) -> bool {
    matches!(update, Update::Begin { .. })
}

fn is_item(update: &Update) -> bool {
    matches!(update, Update::Item { .. })
}

fn is_rows_of(update: &Update, at: &str) -> bool {
    matches!(update, Update::Running { session, .. } if session == at)
}

fn is_opened(update: &Update, at: &str) -> bool {
    matches!(update, Update::Opened { session, .. } if session == at)
}

fn open(shell: &Shell, session: &str) {
    shell.intend(Intent::Open {
        session: session.to_string(),
        agent: did("a"),
    });
}

/// The session's row of your message, sent as `request`.
fn you(text: &str, item: &str, request: &str) -> ChatLine {
    ChatLine {
        request: Some(request.to_string()),
        ..line(text, Tone::You, item)
    }
}

/// The session's reply line for `request`.
fn reply(text: &str, item: &str, request: &str) -> ChatLine {
    ChatLine {
        request: Some(request.to_string()),
        ..line(text, Tone::Reply, item)
    }
}

fn send(tab: u64, session: Option<&str>, agent: &str, text: &str) -> Intent {
    Intent::Send {
        tab,
        session: session.map(str::to_string),
        agent: agent.to_string(),
        text: text.to_string(),
        request: uuid::Uuid::new_v4().to_string(),
        images: Vec::new(),
        steer: false,
    }
}

/// The identity the app picked for `send`.
fn request_of(send: &Intent) -> String {
    match send {
        Intent::Send { request, .. } => request.clone(),
        other => panic!("not a send: {other:?}"),
    }
}

fn turn(session: &str, turn: &str) -> Update {
    Update::Turn {
        session: session.to_string(),
        turn: turn.to_string(),
    }
}

fn ended(session: &str, turn: &str) -> Update {
    Update::TurnEnded {
        session: session.to_string(),
        turn: turn.to_string(),
    }
}

fn item(session: &str, line: ChatLine) -> Update {
    Update::Item {
        session: session.to_string(),
        line,
    }
}

fn rows(session: &str, rows: Vec<Running>) -> Update {
    Update::Running {
        session: session.to_string(),
        rows,
    }
}

/// What the runtime sets on a request it claims and runs.
fn claimed(request: &AgentRequestRow) -> String {
    let generation = format!("g-{}", request.request_id);
    format!(
        r#"lifecycle_state: "processing", execution_generation: "{generation}", execution_lease_secs: 300, execution_lease_expires_at: "2126-01-01T00:00:00Z""#
    )
}

/// The request the shell sent in `session`.
async fn sent_in(node: &ChatNode, session: &str) -> AgentRequestRow {
    let filter = format!(
        r#"session_id: {{ _eq: "{}" }}"#,
        escape_graphql_string(session)
    );
    let mut rows = node.requests(&filter).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.remove(0)
}

/// The folder the stored request `id` names.
async fn folder_of(node: &ChatNode, id: &str) -> Option<String> {
    node.request_row(id).await.input.and_then(|input| input.cwd)
}

/// The folder the request of `send` names, once the shell has sent it.
async fn sent_folder(shell: &Shell, node: &ChatNode, send: Intent) -> Option<String> {
    let id = request_of(&send);
    shell.intend(send);
    let told = shell
        .until(|update| {
            matches!(update, Update::Turn { turn, .. } if *turn == id)
                || matches!(update, Update::Accepted { request, .. } if *request == id)
                || matches!(update, Update::StartFailed { .. })
        })
        .await;
    assert!(
        !matches!(told.last(), Some(Update::StartFailed { .. })),
        "{told:?}"
    );
    folder_of(node, &id).await
}

/// A session of agent `a` whose latest request has ended, and named `folder`.
async fn worked_in(node: &ChatNode, session: &str, folder: Option<&str>) {
    node.session(session, "a").await;
    ran(node, session, "old", "completed", folder).await;
    node.publish_goal(session).await;
}

/// Writes the request `{session}-{id}` in `state`, naming `folder`.
async fn ran(node: &ChatNode, session: &str, id: &str, state: &str, folder: Option<&str>) {
    let input = folder
        .map(|folder| format!(r#", input: {{ cwd: "{folder}" }}"#))
        .unwrap_or_default();
    let fields = format!(r#"content: "work"{input}"#);
    node.request_with(session, &format!("{session}-{id}"), state, &fields)
        .await;
}

#[nuclei::test]
async fn a_session_started_here_names_the_start_folder() {
    let node = ChatNode::new().await;
    let agent = did("a");
    let launch = Launch {
        folder: Some("/tool/project"),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), launch);

    let first = send(0, None, &agent, "hello");
    let named = sent_folder(&shell, &node, first).await;
    assert_eq!(named.as_deref(), Some("/tool/project"));

    shell.intend(Intent::SetGoal {
        tab: 1,
        session: None,
        agent: agent.clone(),
        objective: "ship it".to_string(),
    });
    let told = shell
        .until(|update| matches!(update, Update::Opened { .. }))
        .await;
    let Some(Update::Opened { session, .. }) = told.last() else {
        panic!("{told:?}");
    };
    let goal = sent_in(&node, session).await;
    let named = goal.input.and_then(|input| input.cwd);
    assert_eq!(named.as_deref(), Some("/tool/project"));
    shell.close().await;
}

#[nuclei::test]
async fn a_continued_session_names_its_latest_folder_else_the_start_folder() {
    let node = ChatNode::new().await;
    worked_in(&node, "own", Some("/tool/own")).await;
    worked_in(&node, "bare", None).await;
    let agent = did("a");
    for (session, folder) in [("own", "/tool/own"), ("bare", "/tool/project")] {
        let launch = Launch {
            agent: Some(&agent),
            session: Some(session),
            folder: Some("/tool/project"),
            ..Default::default()
        };
        let shell = open_shell_with(Ok(node.work()), launch);
        let next = send(0, Some(session), &agent, "more");
        let named = sent_folder(&shell, &node, next).await;
        assert_eq!(named.as_deref(), Some(folder), "{session}");
        shell.close().await;
    }
}

#[nuclei::test]
async fn a_session_opened_from_the_list_is_not_moved_to_the_start_folder() {
    let node = ChatNode::new().await;
    worked_in(&node, "own", Some("/tool/own")).await;
    worked_in(&node, "bare", None).await;
    worked_in(&node, "folded", Some("/tool/own")).await;
    // A steer folded into a turn is newer than it and may name no folder.
    ran(&node, "folded", "steer", "superseded", None).await;
    let agent = did("a");
    let launch = Launch {
        folder: Some("/tool/project"),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), launch);

    for (session, folder) in [
        ("own", Some("/tool/own")),
        ("bare", None),
        ("folded", Some("/tool/own")),
    ] {
        let next = send(0, Some(session), &agent, "more");
        let named = sent_folder(&shell, &node, next).await;
        assert_eq!(named.as_deref(), folder, "{session}");
    }
    shell.close().await;
}

#[nuclei::test]
async fn a_shell_on_another_computers_node_names_no_folder() {
    let node = ChatNode::new().await;
    worked_in(&node, "own", Some("/tool/own")).await;
    let agent = did("a");
    let launch = Launch {
        remote: true,
        folder: Some("/tool/project"),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), launch);

    for session in [None, Some("own")] {
        let next = send(0, session, &agent, "more");
        let named = sent_folder(&shell, &node, next).await;
        assert_eq!(named, None, "{session:?}");
    }
    shell.close().await;
}

#[nuclei::test]
async fn a_steer_names_the_running_turns_folder_or_none() {
    let node = ChatNode::new().await;
    let agent = did("a");
    for (session, folder) in [("named", Some("/tool/turn")), ("bare", None)] {
        node.session(session, "a").await;
        ran(&node, session, "running", "processing", folder).await;
        // A message queued behind the turn, naming another folder, is not what a steer joins.
        if folder.is_some() {
            let queued = format!(
                r#"content: "later", input: {{ cwd: "/tool/later", queue: {{ source: "user", policy: "append", queued_after_request_id: "{session}-running" }} }}"#
            );
            node.request_with(session, &format!("{session}-queued"), "pending", &queued)
                .await;
        }
        node.publish_goal(session).await;
        let launch = Launch {
            agent: Some(&agent),
            session: Some(session),
            folder: Some("/tool/project"),
            ..Default::default()
        };
        let shell = open_shell_with(Ok(node.work()), launch);
        open(&shell, session);
        let told = shell.until(|update| is_opened(update, session)).await;
        let running = turn(session, &format!("{session}-running"));
        assert!(told.contains(&running), "{told:?}");

        let mut steer = send(0, Some(session), &agent, "and the docs");
        if let Intent::Send { steer, .. } = &mut steer {
            *steer = true;
        }
        let named = sent_folder(&shell, &node, steer).await;
        assert_eq!(named.as_deref(), folder, "{session}");
        shell.close().await;
    }
}

#[nuclei::test]
async fn a_given_agent_becomes_the_first_tabs_agent() {
    let node = ChatNode::new().await;
    let agent = did("b");
    let opened = Launch {
        agent: Some(&agent),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), opened);
    let (mut app, intended) = connected_app();

    shell.apply_through(&mut app, is_begin).await;

    assert_eq!(app.tabs[0].agent_id, did("b"));
    assert_eq!(app.tabs[0].agent, "b", "named as setup names it");
    assert_eq!(app.notice, None);
    assert!(
        intended.try_recv().is_err(),
        "no prompt, so nothing is sent"
    );
}

#[nuclei::test]
async fn an_unknown_agent_is_named_and_the_first_tab_keeps_the_default() {
    let node = ChatNode::new().await;
    let opened = Launch {
        agent: Some("zed"),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), opened);
    let (mut app, _intended) = connected_app();

    shell.apply_through(&mut app, is_begin).await;

    assert_eq!(app.tabs[0].agent_id, did("a"));
    assert_eq!(
        app.notice.as_deref(),
        Some("agent zed is not open in this shell; using a")
    );
}

/// Every enabled agent is offered, ready or not, the node's default first.
#[nuclei::test]
async fn every_enabled_agent_is_listed_the_default_first() {
    let node = ChatNode::with_agents(&["c", "b", "a"], &["b", "a"]).await;
    let shell = open_shell(node.work());

    let update = shell.next().await;
    let Update::Agents(agents) = update else {
        panic!("{update:?}");
    };
    let listed: Vec<_> = agents
        .into_iter()
        .map(|agent| (agent.id, agent.ready))
        .collect();
    let unready = Readiness::Unavailable("unavailable".to_string());
    assert_eq!(
        listed,
        [
            (did("a"), Readiness::Ready),
            (did("b"), Readiness::Ready),
            (did("c"), unready)
        ]
    );
}

fn no_agent(why: &str) -> Update {
    Update::Connection(Connection::NoAgent(why.to_string()))
}

fn is_woken(update: &Update) -> bool {
    matches!(update, Update::Notice(notice) if notice == "a is ready. Type a message.")
}

/// With no ready agent the shell opens on Setup and says why, its menus and the provider
/// catalog read, and an agent that is ready after a menu action is listed without a restart.
/// D2 = A, through the shell's real readiness read: the runtime published its agent Ready
/// with the process Ready and generations aligned, but its request router failed. The shell
/// lists no runnable agent and says why, in the desktop's words.
#[nuclei::test]
async fn a_shell_on_a_node_whose_router_failed_runs_no_agent_and_says_restart() {
    let node = ChatNode::with_agents(&["a"], &[]).await;
    publish_readiness(&node.access(), &["a"], true).await;
    let shell = open_shell(node.work());
    let (mut app, _intended) = connected_app();

    let told = shell.next().await;
    assert_eq!(told, no_agent(crate::commands::start::ROUTER_FAILED_LINE));
    app.apply(told);
    assert_eq!(
        app.no_agent(),
        Some(crate::commands::start::ROUTER_FAILED_LINE)
    );
    assert!(
        app.picker_matches("").is_empty(),
        "no agent is runnable on a failed router"
    );
}

/// A router can fail before it takes on the active generation (its acknowledgement is the
/// write that failed). The shell still says the router failed, not "cannot answer yet".
#[nuclei::test]
async fn a_shell_on_a_router_that_failed_before_taking_on_its_generation_says_restart() {
    let node = ChatNode::with_agents(&["a"], &[]).await;
    publish_readiness_at(&node.access(), &["a"], true, 0).await;
    let shell = open_shell(node.work());
    let (mut app, _intended) = connected_app();

    let told = shell.next().await;
    assert_eq!(told, no_agent(crate::commands::start::ROUTER_FAILED_LINE));
    app.apply(told);
    assert!(
        app.picker_matches("").is_empty(),
        "no agent is runnable on a failed router"
    );
}

/// The same misaligned row without a router failure is a router still taking on its
/// generation: unchanged, the shell waits and says the agent cannot answer yet.
#[nuclei::test]
async fn a_shell_on_a_router_still_taking_on_its_generation_says_cannot_answer_yet() {
    let node = ChatNode::with_agents(&["a"], &[]).await;
    publish_readiness_at(&node.access(), &["a"], false, 0).await;
    let shell = open_shell(node.work());

    assert_eq!(shell.next().await, no_agent("a cannot answer yet."));
}

#[nuclei::test]
async fn a_shell_with_no_ready_agent_opens_on_setup_and_wakes_after_an_action() {
    let node = ChatNode::with_agents(&["a"], &[]).await;
    let shell = open_shell(node.work());
    let (mut app, intended) = connected_app();

    let told = shell.next().await;
    assert_eq!(told, no_agent("a cannot answer yet."));
    app.apply(told);
    let top = app.layers.last().map(|layer| layer.kind);
    assert_eq!(top, Some(gents_shell::app::layers::LayerKind::Setup));
    assert_eq!(intended.try_iter().collect::<Vec<_>>(), [Intent::ReadSetup]);
    assert_eq!(app.no_agent(), Some("a cannot answer yet."));
    assert!(app.picker_matches("").is_empty());

    shell.intend(Intent::ReadSetup);
    shell
        .until(|update| matches!(update, Update::Setup(Ok(providers)) if !providers.is_empty()))
        .await;
    shell.intend(Intent::ReadMenu(MenuId::Agents));
    let is_agents = |update: &Update| matches!(update, Update::Menu { menu: MenuId::Agents, rows: Ok(rows) } if !rows.is_empty());
    shell.until(is_agents).await;
    // A message has no agent to go to yet.
    shell.intend(send(0, None, &did("a"), "hello"));
    let refused = shell
        .until(|update| matches!(update, Update::StartFailed { .. }))
        .await;
    assert!(matches!(
        refused.last(),
        Some(Update::StartFailed { tab: 0, .. })
    ));

    // A provider saved while no agent can run becomes the default agent's model, and the
    // runtime, here the test, then publishes it ready.
    shell.intend(Intent::SaveBackend {
        connection: gents_shell::source::SetupConnection {
            provider: "local".to_string(),
            method: "optional_api_key".to_string(),
            endpoint: "http://127.0.0.1:1/v1".to_string(),
            key: None,
            account: None,
        },
        model: "served".to_string(),
        settings: Vec::new(),
    });
    let saved = shell
        .until(|update| matches!(update, Update::Saved(_)))
        .await;
    let notice = "saved local: served, now a's model".to_string();
    assert_eq!(saved.last(), Some(&Update::Saved(Ok(notice))));
    let agent = format!(
        r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}) {{ inference_profile_id }} }}"#,
        did("a")
    );
    let bound = node.run(&agent).await;
    assert_eq!(bound["Agent"][0]["inference_profile_id"], "profile-local");
    publish_ready(&node.access(), &["a"]).await;
    let act = MenuAct::SetDefaultAgent {
        agent: did("a"),
        name: "a".to_string(),
    };
    shell.intend(Intent::Act {
        menu: MenuId::Agents,
        act,
    });
    let applied = shell.apply_through(&mut app, is_woken).await;

    let ready = Update::Connection(Connection::Ready);
    let listed = applied
        .iter()
        .position(|update| matches!(update, Update::Agents(agents) if agents.len() == 1));
    let readied = applied.iter().position(|update| *update == ready);
    assert!(listed.is_some() && listed < readied, "{applied:?}");
    assert_eq!(app.connection, Connection::Ready);
    assert_eq!(app.picker_matches("").len(), 1);
    assert_eq!(app.tabs[0].agent_id, did("a"));
    assert_eq!(app.placeholder(usize::MAX), "What should we work on?");

    shell.intend(send(0, None, &did("a"), "hello"));
    let started = shell
        .until(|update| matches!(update, Update::Started { .. } | Update::StartFailed { .. }))
        .await;
    assert!(
        matches!(started.last(), Some(Update::Started { tab: 0, .. })),
        "{started:?}"
    );
}

/// The runtime publishes its readiness a little after a provider is saved, so the shell
/// watches it: an agent that becomes ready is listed with no action at all.
#[nuclei::test]
async fn an_agent_that_becomes_ready_is_listed_as_its_readiness_is_published() {
    let node = ChatNode::with_agents(&["a"], &[]).await;
    let shell = open_shell(node.work());
    assert_eq!(shell.next().await, no_agent("a cannot answer yet."));
    shell
        .until(|update| matches!(update, Update::Background { .. }))
        .await;

    publish_ready(&node.access(), &["a"]).await;

    let told = shell.until(is_woken).await;
    assert!(
        told.contains(&Update::Connection(Connection::Ready)),
        "{told:?}"
    );
}

/// The line says what the runtime published about the default agent, and what clears it.
#[test]
fn the_reason_no_agent_can_run_is_the_default_agents() {
    use gents_protocol::node_readiness::{
        AgentReadinessEntry, AgentReadinessState, AgentReadinessUnavailableReason as Reason,
        NodeReadinessProcessState, NodeReadinessSnapshot, NODE_READINESS_FORMAT_VERSION,
    };
    let views = [
        super::testing::agent("engineer", "The Engineer", true, true),
        super::testing::agent("other", "Other", true, false),
    ];
    let snapshot = |state, reason| NodeReadinessSnapshot {
        format_version: NODE_READINESS_FORMAT_VERSION,
        process_state: NodeReadinessProcessState::Ready,
        active_generation: 1,
        router_generation: 1,
        default_agent_did: "engineer".to_string(),
        agents: vec![AgentReadinessEntry {
            agent_did: "engineer".to_string(),
            state,
            reason,
            effective_inference: None,
        }],
        router_failed: false,
    };
    let why = |reason| {
        let snapshot = snapshot(AgentReadinessState::Unavailable, Some(reason));
        source::unready(&views, Some(&snapshot)).expect("it cannot run")
    };
    let no_model =
        "No model is connected yet, so The Engineer cannot answer. Add a provider to connect one.";
    assert_eq!(why(Reason::BackendNotConfigured), no_model);
    assert_eq!(why(Reason::CredentialsRequired), no_model);
    assert_eq!(
        why(Reason::BackendTemporarilyUnavailable),
        "The Engineer's model cannot be reached, so it cannot answer. Start it, or add a provider."
    );
    assert_eq!(
        why(Reason::AgentDisabled),
        "The Engineer cannot answer yet: behavior is disabled."
    );
    assert_eq!(
        source::unready(&views, None).as_deref(),
        Some("The Engineer cannot answer yet.")
    );
    let ready = snapshot(AgentReadinessState::Ready, None);
    assert_eq!(source::unready(&views, Some(&ready)), None);
    let failed = NodeReadinessSnapshot {
        router_failed: true,
        ..snapshot(AgentReadinessState::Ready, None)
    };
    assert_eq!(
        source::unready(&views, Some(&failed)).as_deref(),
        Some(crate::commands::start::ROUTER_FAILED_LINE),
        "a failed router outranks the default agent's own Ready entry"
    );
}

/// `Begin` is told straight after `Agents`, before the first sweep, so a send the user makes
/// while the sweep runs comes after it in the shell's one queue of updates and keys.
#[nuclei::test]
async fn begin_follows_agents_before_the_first_session_sweep() {
    let node = ChatNode::new().await;
    let opened = Launch {
        prompt: Some("hello"),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), opened);
    let (mut app, _intended) = connected_app();

    let applied = shell
        .apply_through(&mut app, |update| matches!(update, Update::Sessions(_)))
        .await;

    assert!(
        matches!(
            applied.as_slice(),
            [
                Update::Agents(_),
                Update::Begin { .. },
                Update::Connection(Connection::Ready),
                Update::Sessions(_)
            ]
        ),
        "{applied:?}"
    );
}

const IMPORTED_TITLE: &str = "📖 READ: Investigate note create batch write stall";

/// An archived session with a stored title and no request, as an import leaves it.
async fn import_archived(node: &ChatNode, archive_revision: i64) {
    node.session("imported", "a").await;
    let input = json!({
        "title": { "text": IMPORTED_TITLE, "source": "generated" },
        "archived_at": "2026-11-05T12:00:00Z",
        "archive_revision": archive_revision,
    });
    let input = gents_protocol::graphql::graphql_input_literal(&input).unwrap();
    node.run(&format!(
        r#"mutation {{ update_AgentSession(filter: {{ session_id: {{ _eq: "imported" }} }}, input: {input}) {{ _docID }} }}"#
    ))
    .await;
}

/// The imported session opened as `gents --continue` opens it, once the lists are told: the
/// shell, the app it fed, and the app's opening of the session, not yet sent.
async fn continue_imported(work: Work) -> (Shell, App, Intent) {
    let agent = did("a");
    let launch = Launch {
        agent: Some(&agent),
        session: Some("imported"),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(work), launch);
    let (mut app, intended) = connected_app();
    let listed = shell
        .apply_through(&mut app, |update| matches!(update, Update::Sessions(_)))
        .await;
    assert_eq!(
        listed.last(),
        Some(&Update::Sessions(Vec::new())),
        "no list holds an archived session"
    );
    let open = intended.try_recv().expect("continuing opens the session");
    (shell, app, open)
}

async fn archived_at(node: &ChatNode) -> Value {
    let read = node
        .run(r#"{ AgentSession(filter: { session_id: { _eq: "imported" } }) { archived_at } }"#)
        .await;
    read["AgentSession"][0]["archived_at"].clone()
}

#[nuclei::test]
async fn a_continued_archived_session_keeps_its_title_and_rejoins_the_list() {
    let node = ChatNode::new().await;
    import_archived(&node, 0).await;
    let (shell, mut app, open) = continue_imported(node.work()).await;
    shell.intend(open);
    shell
        .apply_through(&mut app, |update| is_opened(update, "imported"))
        .await;

    assert_eq!(app.tabs[0].name, IMPORTED_TITLE);
    assert_eq!(app.notice, None);
    assert_eq!(archived_at(&node).await, Value::Null);
    shell
        .apply_through(&mut app, |update| lists(update, "imported"))
        .await;
    assert_eq!(app.tabs[0].name, IMPORTED_TITLE);
    shell.close().await;
}

/// A large transcript takes long to read, and the tab is named all the while.
#[nuclei::test]
async fn a_continued_session_is_named_before_its_transcript_is_read() {
    let node = ChatNode::new().await;
    import_archived(&node, 0).await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let (shell, mut app, open) = continue_imported(fake.work()).await;

    let mut transcript = fake.hold_answer("AgentMessage");
    shell.intend(open);
    while app.tabs[0].name != IMPORTED_TITLE {
        app.apply(shell.next().await);
    }
    transcript.answered().await;

    drop(transcript);
    shell
        .apply_through(&mut app, |update| is_opened(update, "imported"))
        .await;
    shell.close().await;
}

/// An archive revision at its limit is one the session owner refuses to move.
#[nuclei::test]
async fn a_refused_unarchive_still_opens_the_continued_session() {
    let node = ChatNode::new().await;
    import_archived(&node, i64::MAX).await;
    let (shell, mut app, open) = continue_imported(node.work()).await;
    shell.intend(open);
    shell
        .apply_through(&mut app, |update| is_opened(update, "imported"))
        .await;

    assert_eq!(app.tabs[0].name, IMPORTED_TITLE);
    assert_eq!(app.tabs[0].session.as_deref(), Some("imported"));
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Could not unarchive this session:")),
        "{:?}",
        app.notice
    );
    assert_ne!(archived_at(&node).await, Value::Null);
    shell.close().await;
}

/// As `gents --continue s1` opens it: `Continue` takes `Begin`'s place, before `Ready`, so no
/// key the user presses while the session lists load can reach the starter tab first.
#[nuclei::test]
async fn a_continued_session_is_told_where_begin_would_be() {
    let node = ChatNode::new().await;
    let agent = did("b");
    let opened = Launch {
        agent: Some(&agent),
        session: Some("s1"),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), opened);
    let (mut app, _intended) = connected_app();

    let applied = shell
        .apply_through(&mut app, |update| matches!(update, Update::Sessions(_)))
        .await;

    let continued = Update::Continue {
        session: "s1".to_string(),
        agent: Some(did("b")),
    };
    assert!(
        matches!(
            applied.as_slice(),
            [
                Update::Agents(_),
                found,
                Update::Connection(Connection::Ready),
                Update::Sessions(_)
            ] if *found == continued
        ),
        "{applied:?}"
    );
    assert_eq!(app.tabs[0].session.as_deref(), Some("s1"));
    assert_eq!(app.tabs[0].agent_id, did("b"));
}

#[nuclei::test]
async fn a_given_prompt_is_sent_once_as_the_first_tabs_first_message() {
    let node = ChatNode::new().await;
    let agent = did("b");
    let opened = Launch {
        agent: Some(&agent),
        prompt: Some("hello"),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), opened);
    let (mut app, intended) = connected_app();

    let applied = shell.apply_through(&mut app, is_begin).await;
    assert!(matches!(applied[0], Update::Agents(_)), "{applied:?}");
    let sent = intended.try_recv().expect("the prompt goes out");
    assert!(intended.try_recv().is_err(), "the prompt goes out once");
    let drawn = app.tabs[0]
        .lines
        .iter()
        .map(|line| (line.text.as_str(), line.tone));
    let drawn: Vec<_> = drawn.collect();
    assert_eq!(
        drawn,
        [("hello", Tone::You), ("", Tone::Plain)],
        "drawn before any update"
    );
    assert!(
        matches!(&sent, Intent::Send { tab: 0, session: None, agent, text, .. }
            if *agent == did("b") && text == "hello"),
        "{sent:?}"
    );
    shell.intend(sent);
    shell
        .apply_through(&mut app, |update| matches!(update, Update::Turn { .. }))
        .await;
    let session = app.tabs[0].session.clone().expect("the tab's new session");
    let request = sent_in(&node, &session).await;
    assert_eq!(
        (request.content.as_deref(), request.agent_did.as_deref()),
        (Some("hello"), Some(did("b").as_str()))
    );
    // The runtime publishes the prompt it claims.
    node.text(&request, 0, MessageRole::User, "hello").await;
    shell.apply_through(&mut app, is_item).await;

    let said = you("hello", "m0", &request.request_id);
    assert_eq!(app.tabs[0].lines, [said, blank()], "the row took its place");
}

#[nuclei::test]
async fn with_no_agent_or_prompt_the_shell_opens_as_before() {
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    let (mut app, intended) = connected_app();

    let applied = shell
        .apply_through(&mut app, |update| {
            matches!(update, Update::Background { .. })
        })
        .await;

    assert_eq!(applied.len(), 5, "{applied:?}");
    assert_eq!(shell.quiet().await, None, "nothing else was queued");
    assert_eq!(app.tabs[0].agent_id, did("a"));
    assert_eq!(app.notice, None);
    assert!(intended.try_recv().is_err());
}

#[nuclei::test]
async fn sessions_from_every_agent_merge_newest_first() {
    let node = ChatNode::new().await;
    for (session, agent) in [("a2", "a"), ("b1", "b"), ("a1", "a")] {
        node.session(session, agent).await;
    }
    let shell = open_shell(node.work());

    let sessions = shell.ready().await;

    let listed: Vec<_> = sessions
        .iter()
        .map(|session| (session.id.as_str(), session.agent.clone()))
        .collect();
    assert_eq!(
        listed,
        [("a1", did("a")), ("b1", did("b")), ("a2", did("a"))]
    );
}

#[nuclei::test]
async fn opening_a_session_sends_its_transcript_and_running_turn() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let first = node.request("s1", "t1", "completed").await;
    node.text(&first, 0, MessageRole::User, "hello").await;
    node.text(&first, 1, MessageRole::Assistant, "hi").await;
    let running = node.request("s1", "t2", "processing").await;
    node.text(&running, 2, MessageRole::User, "and now?").await;
    let shell = open_shell(node.work());
    shell.ready().await;

    open(&shell, "s1");

    let opened = Update::Opened {
        session: "s1".to_string(),
        lines: vec![
            you("hello", "m0", "t1"),
            blank(),
            reply("hi", "m1", "t1"),
            blank(),
            you("and now?", "m2", "t2"),
            blank(),
        ],
    };
    assert_eq!(
        shell.next().await,
        turn("s1", "t2"),
        "before the transcript"
    );
    assert_eq!(shell.next().await, opened);
    assert_eq!(shell.next().await, rows("s1", Vec::new()));
    reread(&shell, 1).await;

    node.text(&running, 3, MessageRole::Assistant, "still going")
        .await;
    let still = item("s1", reply("still going", "m3", "t2"));
    let read = shell.until(is_item).await;
    assert_eq!(read.last(), Some(&still));
}

/// The model call `call` of `request`, its `seq`th, which accounted `used` input tokens.
async fn accounted_call(
    node: &ChatNode,
    request: &AgentRequestRow,
    call: &str,
    seq: u32,
    used: usize,
) {
    let call = json!({
        "call_id": call, "request_id": request.request_id, "request_doc_id": request.doc_id,
        "call_seq": seq, "session_id": request.session_id, "node_did": OWNER,
        "agent_did": did("a"), "call_kind": "inference", "call_state": "completed",
        "queued_at": node.next_at(),
        "context_accounting_json": accounting(used),
    });
    let mutation = "mutation($input: InferenceCallMutationInputArg!) { create_InferenceCall(input: $input) { _docID } }";
    node.create(mutation, json!({ "input": call }), "InferenceCall")
        .await;
}

#[nuclei::test]
async fn an_opened_sessions_context_is_told_and_follows_newer_calls() {
    let told = |used| Update::Context {
        session: "s1".to_string(),
        context: gents_shell::source::Context {
            used,
            window: 200_000,
            threshold: 150_000,
        },
    };
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let request = node.request("s1", "t1", "completed").await;
    node.text(&request, 0, MessageRole::User, "hello").await;
    accounted_call(&node, &request, "c1", 1, 84_312).await;
    let shell = open_shell(node.work());
    shell.ready().await;

    open(&shell, "s1");

    let read = shell
        .until(|update| matches!(update, Update::Context { .. }))
        .await;
    assert_eq!(read.last(), Some(&told(84_312)));
    let before = &read[..read.len() - 1];
    assert!(
        before.iter().any(|update| is_opened(update, "s1")),
        "{read:?}"
    );

    accounted_call(&node, &request, "c2", 2, 118_402).await;
    shell.until(|update| *update == told(118_402)).await;
}

/// A node's change to a model call of `session`, as its feed sends it.
fn call_changed(fake: &FakeGraphql, session: &str) {
    let document = change_subscription("InferenceCall", Some(OWNER));
    let row = json!({ "_docID": "bae-1", "_deleted": false, "session_id": session });
    fake.send_next(&document, "InferenceCall", row);
}

#[nuclei::test]
async fn a_sessions_context_is_read_again_only_after_its_own_calls() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let request = node.request("s1", "t1", "completed").await;
    node.text(&request, 0, MessageRole::User, "hello").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    open(&shell, "s1");
    shell.until(|update| is_opened(update, "s1")).await;
    let searches = || {
        let queries = fake.queries();
        let searches = queries.iter().filter(|query| {
            !query.starts_with("subscription") && query.contains("context_accounting_json")
        });
        searches.count()
    };
    // Neither another session's call nor a message change searches its context again: none
    // was found. `found_none` is what that one search posted.
    let found_none = searches();
    assert!(found_none > 0, "{:?}", fake.queries());
    call_changed(&fake, "s2");
    accounted_call(&fake.node, &request, "c1", 1, 84_312).await;
    // One feed delivers in order, so the other session's call is heard before this one.
    call_changed(&fake, "s1");
    shell
        .until(|update| matches!(update, Update::Context { context, .. } if context.used == 84_312))
        .await;
    // A read that tells this message also carried whatever was owed before it.
    fake.node
        .text(&request, 1, MessageRole::Assistant, "done")
        .await;
    fake.chat_changed("AgentMessage");
    shell.until(is_item).await;
    assert_eq!(
        searches(),
        2 * found_none,
        "one more search, for its own call"
    );
}

/// Calls made while their feed was down are told to nobody, so the read that opens it again
/// searches for them.
#[nuclei::test]
async fn a_context_is_read_again_once_its_calls_feed_is_back() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let request = node.request("s1", "t1", "completed").await;
    node.text(&request, 0, MessageRole::User, "hello").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    fake.refuse_chat("InferenceCall");
    let shell = open_shell(fake.work());
    shell
        .until(|update| matches!(update, Update::Sessions(_)))
        .await;
    open(&shell, "s1");
    shell.until(|update| is_opened(update, "s1")).await;

    accounted_call(&fake.node, &request, "c1", 1, 84_312).await;
    fake.chat_changed("AgentMessage");
    shell
        .until(|update| matches!(update, Update::Context { context, .. } if context.used == 84_312))
        .await;
}

/// What changed while a feed was down is told to nobody, so the read that opens it again reads
/// every open session, not only those the change that started it names.
#[nuclei::test]
async fn a_session_is_read_again_once_a_failed_feed_is_back() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let request = node.request("s1", "t1", "completed").await;
    node.text(&request, 0, MessageRole::User, "hello").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    fake.refuse_chat("AgentMessage");
    let shell = open_shell(fake.work());
    shell
        .until(|update| matches!(update, Update::Sessions(_)))
        .await;
    open(&shell, "s1");
    shell.until(|update| is_opened(update, "s1")).await;

    let node = &fake.node;
    node.text(&request, 1, MessageRole::Assistant, "missed reply")
        .await;
    fake.scope_changed("AgentToolCall", "another", OWNER);
    shell
        .until(|update| format!("{update:?}").contains("missed reply"))
        .await;
}

/// A rename made while the session feed was down is told to nobody, so the read that opens the
/// feed again reads the node.
#[nuclei::test]
async fn a_rename_missed_by_a_failed_session_feed_is_listed_once_it_is_back() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    fake.refuse_chat("AgentSession");
    let shell = open_shell(fake.work());
    shell
        .until(|update| matches!(update, Update::Sessions(_)))
        .await;

    fake.node
        .run(r#"mutation { update_AgentSession(filter: { session_id: { _eq: "s1" } }, input: { title: { text: "new name", source: "generated" } }) { _docID } }"#)
        .await;
    fake.scope_changed("AgentToolCall", "another", OWNER);
    shell
        .until(|update| {
            matches!(update, Update::Sessions(listed) if listed.iter().any(|session| session.name == "new name"))
        })
        .await;
}

/// A feed that failed to open is tried again at the next renewal of another, with no change
/// to ask for it and long before the renewal that reads.
#[nuclei::test]
async fn a_failed_feed_is_opened_again_at_the_next_renewal() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    fake.refuse_chat("AgentSession");
    let mut work = fake.work();
    work.endpoint = work.endpoint.with_bearer_lifetime(Duration::from_secs(2));
    let shell = open_shell(work);
    shell
        .until(|update| matches!(update, Update::Sessions(_)))
        .await;

    fake.node
        .run(r#"mutation { update_AgentSession(filter: { session_id: { _eq: "s1" } }, input: { title: { text: "new name", source: "generated" } }) { _docID } }"#)
        .await;
    shell
        .until(|update| {
            matches!(update, Update::Sessions(listed) if listed.iter().any(|session| session.name == "new name"))
        })
        .await;
    assert!(fake.subscribed(&change_subscription("AgentRequest", Some(OWNER))) < 10);
}

/// A renewal opens the new subscription before it drops the old, so it reads nothing: the node's
/// sessions are read once, and again only when a change asks.
#[nuclei::test]
async fn a_renewed_chat_feed_reads_nothing_again() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let request = node.request("s1", "t1", "completed").await;
    node.text(&request, 0, MessageRole::User, "hello").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let mut work = fake.work();
    work.endpoint = work.endpoint.with_bearer_lifetime(Duration::from_secs(2));
    let shell = open_shell(work);
    shell
        .until(|update| matches!(update, Update::Sessions(_)))
        .await;

    let sessions = change_subscription("AgentSession", Some(OWNER));
    let requests = change_subscription("AgentRequest", Some(OWNER));
    fake.posted(&sessions, 3).await;
    fake.posted(&requests, 3).await;
    assert_eq!(fake.node_reads(), 1);

    // A change on a renewed feed is still heard.
    fake.node.session("s2", "a").await;
    fake.scope_changed("AgentSession", "s2", OWNER);
    shell
        .until(|update| matches!(update, Update::Sessions(listed) if listed.len() == 2))
        .await;
}

/// Where each text sits among the conversation's rows.
fn row_of(app: &App, text: &str) -> Option<usize> {
    let rows = app.conversation_rows(120);
    rows.iter().position(|(row, _)| row.contains(text))
}

fn diff_view(app: &App) -> Vec<String> {
    let rows = app.view_rows(View::Diff);
    rows.iter().map(|row| row.text.to_string()).collect()
}

fn is_s1_rows(update: &Update) -> bool {
    is_rows_of(update, "s1")
}

/// An edit of `path` from `before` to `after`, recorded as the runtime records a native file
/// edit's versions, by `request`'s `edit` call at `sequence`.
async fn edit(
    node: &ChatNode,
    request: &AgentRequestRow,
    sequence: u32,
    path: &str,
    before: Option<&str>,
    after: &str,
) {
    edit_in(node, request, sequence, path, before, after, "completed").await;
}

async fn edit_in(
    node: &ChatNode,
    request: &AgentRequestRow,
    sequence: u32,
    path: &str,
    before: Option<&str>,
    after: &str,
    state: &str,
) -> String {
    let arguments = json!({ "path": path });
    let tool = node
        .tool(request, sequence, "edit", arguments, state, None)
        .await;
    if state == "completed" {
        record(node, request, &tool, path, before, after).await;
    }
    tool
}

/// The versions of `path` the runtime recorded for `tool`'s edit.
async fn record(
    node: &ChatNode,
    request: &AgentRequestRow,
    tool: &str,
    path: &str,
    before: Option<&str>,
    after: &str,
) {
    use base64::Engine as _;
    use gents_protocol::file_changes::{
        FileChangeImages, FileImage, FilePermissions, ToolFileChanges, FILE_CHANGES_VERSION,
    };
    use gents_store::identity::NodeIdentity as _;
    let image = |text: Option<&str>| match text {
        None => FileImage::Missing,
        Some(text) => FileImage::File {
            content_hash: {
                use sha2::Digest as _;
                let digest = sha2::Sha256::digest(text.as_bytes());
                let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
                format!("sha256:{hex}")
            },
            data: base64::engine::general_purpose::STANDARD.encode(text),
            permissions: FilePermissions {
                readonly: false,
                unix_mode: None,
            },
            links: None,
        },
    };
    let changes = ToolFileChanges {
        version: FILE_CHANGES_VERSION,
        tool_call_doc_id: tool.to_string(),
        changes: vec![FileChangeImages {
            root: "/srv/root".to_string(),
            path: path.to_string(),
            before: image(before),
            after: image(Some(after)),
        }],
    };
    let input = json!({ "input": {
        "tool_call_doc_id": tool, "request_doc_id": request.doc_id,
        "node_did": OWNER, "session_id": request.session_id,
        "requester_did": request.requester_did, "file_changes": changes,
    }});
    let mutation = "mutation($input: ToolFileChangeMutationInputArg!) { create_ToolFileChange(input: $input) { _docID } }";
    // Only the session's Agent records what its tools changed.
    let agent = agent_identity("a");
    let actor: ::identity::Did = agent.did().parse().unwrap();
    gents_store::identity::GrantSet::AgentBaseline
        .grant(
            &ConfigAccess::local_as(node._node.clone(), OWNER.parse().unwrap()),
            &actor,
        )
        .await
        .unwrap();
    ConfigAccess::local_managed_agent(node._node.clone(), actor, agent.as_ref())
        .unwrap()
        .transact_write("test.chat_node.edit", |txn| {
            let input = &input;
            Box::pin(async move {
                let created = txn.execute_with_variables(mutation, input).await?;
                let doc = gents_store::graphql::created_doc_id(&created, "ToolFileChange")?;
                let reader = test_user().did().parse()?;
                txn.add_actor_relationship("ToolFileChange", &doc, "reader", &reader)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

#[nuclei::test]
async fn an_opened_sessions_changes_carry_their_turns() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let first = node.request("s1", "t1", "completed").await;
    node.text(&first, 0, MessageRole::User, "edit it").await;
    edit(&node, &first, 1, "a.rs", Some("a\n"), "b\n").await;
    let second = node.request("s1", "t2", "completed").await;
    edit(&node, &second, 2, "b.rs", None, "x\n").await;
    let shell = open_shell(node.work());
    let (mut app, _intended) = connected_app();
    app.tabs[0].session = Some("s1".to_string());
    let ready = |update: &Update| matches!(update, Update::Background { .. });
    shell.apply_through(&mut app, ready).await;

    open(&shell, "s1");
    let applied = shell.apply_through(&mut app, is_s1_rows).await;

    let opened = applied.iter().find_map(|update| match update {
        Update::Opened { lines, .. } => Some(lines),
        _ => None,
    });
    let turns: Vec<_> = opened
        .expect("the transcript")
        .iter()
        .filter_map(|line| line.change.as_ref())
        .map(|change| change.turn.as_str())
        .collect();
    assert_eq!(turns, ["t1", "t2"]);
    let rows = app.conversation_rows(120);
    let header = |text: &str| rows.iter().position(|(row, _)| row == text);
    let first = header("  1 file changed  +1 -1").expect("t1's card");
    let second = header("  1 file changed  +1").expect("t2's card");
    assert!(first < second, "{rows:#?}");
    let view = diff_view(&app);
    let added = view.iter().position(|row| row.contains("A b.rs"));
    let edited = view.iter().position(|row| row.contains("M a.rs"));
    assert!(added.expect("b.rs") < edited.expect("a.rs"), "{view:?}");
}

#[nuclei::test]
async fn a_streamed_file_change_shows_its_card_when_the_turn_completes() {
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    let (mut app, _intended) = connected_app();
    let ready = |update: &Update| matches!(update, Update::Background { .. });
    shell.apply_through(&mut app, ready).await;

    shell.intend(send(app.tabs[0].id, None, &did("a"), "edit it"));
    let started = |update: &Update| matches!(update, Update::Turn { .. });
    shell.apply_through(&mut app, started).await;
    let session = app.tabs[0].session.clone().unwrap();
    let request = sent_in(&node, &session).await;
    assert_eq!(
        app.tabs[0].turn.as_deref(),
        Some(request.request_id.as_str())
    );
    node.update(&request, &claimed(&request)).await;
    let running = edit_in(&node, &request, 0, "a.rs", None, "", "running").await;
    shell.apply_through(&mut app, is_item).await;
    assert!(row_of(&app, "… edit  a.rs").is_some());

    // The runtime commits an edit's versions beside its end.
    record(&node, &request, &running, "a.rs", Some("a\n"), "b\n").await;
    let tool = escape_graphql_string(&running);
    node.run(&format!(
        r#"mutation {{ update_AgentToolCall(docID: "{tool}", input: {{ lifecycle_state: "completed" }}) {{ _docID }} }}"#
    ))
    .await;
    let changed =
        |update: &Update| matches!(update, Update::Item { line, .. } if line.change.is_some());
    shell.apply_through(&mut app, changed).await;
    assert!(row_of(&app, "✓ edit  a.rs").is_some());
    assert_eq!(row_of(&app, "1 file changed"), None, "the turn still runs");

    node.update(&request, r#"lifecycle_state: "completed""#)
        .await;
    let turn_ended = |update: &Update| matches!(update, Update::TurnEnded { .. });
    shell.apply_through(&mut app, turn_ended).await;
    assert!(row_of(&app, "1 file changed  +1 -1").is_some());
    app.show_file(0);
    assert!(app.diff_rows(0).contains(&(" +b".to_string(), Tone::Add)));
}

/// A running turn has no card, from the first update the tab applies.
#[nuclei::test]
async fn opening_a_session_with_a_running_turn_never_shows_its_card() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let first = node.request("s1", "t1", "completed").await;
    node.text(&first, 0, MessageRole::User, "edit it").await;
    edit(&node, &first, 1, "a.rs", Some("a\n"), "b\n").await;
    let running = node.request("s1", "t2", "processing").await;
    node.text(&running, 2, MessageRole::User, "and add one")
        .await;
    edit(&node, &running, 3, "b.rs", None, "x\n").await;
    let shell = open_shell(node.work());
    let (mut app, _intended) = connected_app();
    app.tabs[0].session = Some("s1".to_string());
    let ready = |update: &Update| matches!(update, Update::Background { .. });
    shell.apply_through(&mut app, ready).await;

    open(&shell, "s1");
    let card = |app: &App, text: &str| {
        let rows = app.conversation_rows(120);
        rows.iter().any(|(row, _)| row == text)
    };
    loop {
        let update = shell.next().await;
        app.apply(update.clone());
        assert!(!card(&app, "  1 file changed  +1"), "after {update:?}");
        if is_s1_rows(&update) {
            break;
        }
    }
    assert_eq!(app.tabs[0].turn.as_deref(), Some("t2"));
    assert!(
        card(&app, "  1 file changed  +1 -1"),
        "the ended turn's card"
    );
}

/// Opening a tab again replaces the changes it shows with the reread transcript's.
#[nuclei::test]
async fn reopening_a_session_shows_only_the_reread_changes() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let first = node.request("s1", "t1", "completed").await;
    edit(&node, &first, 0, "a.rs", Some("a\n"), "b\n").await;
    let shell = open_shell(node.work());
    let (mut app, _intended) = connected_app();
    app.tabs[0].session = Some("s1".to_string());
    let ready = |update: &Update| matches!(update, Update::Background { .. });
    shell.apply_through(&mut app, ready).await;
    open(&shell, "s1");
    shell.apply_through(&mut app, is_s1_rows).await;
    // Then the reread opening asks for.
    shell.apply_through(&mut app, is_s1_rows).await;
    assert!(row_of(&app, "M a.rs").is_some());

    // A session's newest page: an older one's edits are not on it.
    let later = node.request("s1", "t2", "completed").await;
    for sequence in 1..=60 {
        node.text(&later, sequence, MessageRole::Assistant, "more")
            .await;
    }
    edit(&node, &later, 61, "z.rs", Some("a\n"), "b\n").await;
    open(&shell, "s1");
    shell.apply_through(&mut app, is_s1_rows).await;

    assert!(row_of(&app, "M z.rs").is_some());
    assert_eq!(row_of(&app, "a.rs"), None);
    let view = diff_view(&app);
    assert!(view.iter().any(|row| row.contains("M z.rs")), "{view:?}");
    assert!(!view.iter().any(|row| row.contains("a.rs")), "{view:?}");
}

fn row(id: &str, status: &str, state: RunState) -> Running {
    Running {
        name: "researcher".to_string(),
        job: format!("{id} job"),
        status: status.to_string(),
        state,
        opens: Opens::Agent(id.to_string()),
    }
}

/// `s1`, on agent `a`, whose request `r1` started a subagent session for each of `children` on
/// agent `researcher`, with its latest request in that state.
async fn spawned(node: &ChatNode, children: &[(&str, &str)]) -> AgentRequestRow {
    node.session("s1", "a").await;
    let request = node.request("s1", "r1", "completed").await;
    for (child, state) in children {
        node.child(&request, child, "researcher").await;
        if *state != "completed" {
            node.request(child, &format!("{child}-r2"), state).await;
        }
    }
    request
}

#[nuclei::test]
async fn opening_a_session_lists_its_subagents_as_running_rows() {
    let node = ChatNode::new().await;
    spawned(&node, &[("c1", "completed"), ("c3", "failed")]).await;
    let shell = open_shell(node.work());
    shell.ready().await;

    open(&shell, "s1");

    let opened = shell.next().await;
    assert!(is_opened(&opened, "s1"), "{opened:?}");
    let expected = vec![
        row("c1", "done", RunState::Done),
        row("c3", "stopped", RunState::Failed),
    ];
    assert_eq!(shell.next().await, rows("s1", expected));
}

#[nuclei::test]
async fn a_working_subagents_end_refreshes_the_rows() {
    let node = ChatNode::new().await;
    spawned(&node, &[("c1", "processing")]).await;
    let shell = open_shell(node.work());
    shell.ready().await;

    open(&shell, "s1");
    let opened = shell.next().await;
    assert!(is_opened(&opened, "s1"), "{opened:?}");
    let working = vec![row("c1", "working", RunState::Working)];
    assert_eq!(shell.next().await, rows("s1", working));
    reread(&shell, 1).await;

    let latest = node.request_row("c1-r2").await;
    node.update(&latest, r#"lifecycle_state: "completed""#)
        .await;

    let finished = rows("s1", vec![row("c1", "done", RunState::Done)]);
    let read = shell.until(is_s1_rows).await;
    assert_eq!(read.last(), Some(&finished));
}

#[nuclei::test]
async fn a_spawn_on_the_open_session_relists_its_subagents() {
    let node = ChatNode::new().await;
    let request = spawned(&node, &[]).await;
    let shell = open_shell(node.work());
    shell.ready().await;
    open(&shell, "s1");
    shell.next().await;
    assert_eq!(shell.next().await, rows("s1", Vec::new()));
    reread(&shell, 1).await;

    node.child(&request, "c1", "researcher").await;

    let spawned = rows("s1", vec![row("c1", "done", RunState::Done)]);
    let read = shell.until(is_s1_rows).await;
    assert_eq!(read.last(), Some(&spawned));
}

#[nuclei::test]
async fn opening_a_subagent_shows_it_and_streams_it() {
    let node = ChatNode::new().await;
    spawned(&node, &[("c1", "processing")]).await;
    let working = node.request_row("c1-r2").await;
    node.text(&working, 0, MessageRole::User, "look into it")
        .await;
    let shell = open_shell(node.work());
    shell.ready().await;

    shell.intend(Intent::Open {
        session: "c1".to_string(),
        agent: did("researcher"),
    });

    let opened = Update::Opened {
        session: "c1".to_string(),
        lines: vec![you("look into it", "m0", "c1-r2"), blank()],
    };
    assert_eq!(shell.next().await, turn("c1", "c1-r2"));
    assert_eq!(shell.next().await, opened);
    assert_eq!(shell.next().await, rows("c1", Vec::new()));
    reread(&shell, 1).await;
    node.flush(&working, 0, "found").await;
    let delta = Update::Item {
        session: "c1".to_string(),
        line: reply("found", "m1", "c1-r2"),
    };
    let read = shell.until(is_item).await;
    assert_eq!(read.last(), Some(&delta));
}

#[nuclei::test]
async fn a_first_send_starts_a_session_then_a_turn() {
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    shell.ready().await;

    shell.intend(send(7, None, &did("a"), "hello"));

    let Update::Started { tab: 7, session } = shell.next().await else {
        panic!("Started first");
    };
    let started = shell.next().await;
    let request = sent_in(&node, &session).await;
    assert_eq!(started, turn(&session, &request.request_id));
    first_send_rereads(&shell, &session).await;
    assert_eq!(request.content.as_deref(), Some("hello"));
    let input = request.input.clone().unwrap_or_default();
    let queue = input.queue.expect("a user message is queued");
    assert_eq!(
        queue.delivery,
        gents_protocol::request_input::QueueDelivery::Queue,
        "it queues after a running turn: the shell has no steer choice"
    );
    node.text(&request, 0, MessageRole::User, "hello").await;
    let said = item(&session, you("hello", "m0", &request.request_id));
    let read = shell.until(is_item).await;
    assert_eq!(read, [said]);
}

#[nuclei::test]
async fn a_send_is_held_once_under_the_identity_it_carries() {
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    shell.ready().await;
    let message = send(1, Some("s1"), &did("a"), "hello");
    let request = request_of(&message);
    let held = turn("s1", &request);
    let is_turn = |update: &Update| matches!(update, Update::Turn { .. });

    shell.intend(message.clone());
    assert_eq!(shell.until(is_turn).await.last(), Some(&held));
    shell.intend(message.clone());
    assert_eq!(shell.until(is_turn).await.last(), Some(&held));

    assert_eq!(sent_in(&node, "s1").await.request_id, request);
}

#[test]
fn a_sent_request_ends_unclaimed_as_the_lean_optimistic_send_owner_decides() {
    use gents_lean_vocab::families::client_optimistic_send_ended_unclaimed as ended;
    let cases = ended::cases::<String, String>();
    assert_eq!(cases.len(), 44);
    for case in cases {
        let state = RequestLifecycleState::parse(&case.input.state).unwrap();
        let removed = gents_session::request::lifecycle::REMOVED_REASON;
        let row = AgentRequestRow {
            lifecycle_state: Some(state),
            claimed_at: case
                .input
                .claimed
                .then(|| "2026-12-08T00:00:00Z".to_string()),
            failure_reason: case.input.removed.then(|| removed.to_string()),
            ..Default::default()
        };
        case.check(source::ended_unclaimed(&row).map(|ending| ending.name().into()));
    }
}

#[nuclei::test]
async fn a_send_the_runtime_ends_before_its_turn_is_told_ended() {
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    shell.ready().await;
    let message = send(1, Some("s1"), &did("a"), "hello");
    let request = request_of(&message);
    shell.intend(message);
    shell
        .until(|update| matches!(update, Update::Turn { .. }))
        .await;

    let sent = sent_in(&node, "s1").await;
    node.update(&sent, r#"lifecycle_state: "interrupted""#)
        .await;
    let ended = Update::Ended {
        session: "s1".to_string(),
        request,
        ending: Ending::Interrupted,
    };
    let is_ended = |update: &Update| matches!(update, Update::Ended { .. });
    assert_eq!(shell.until(is_ended).await.last(), Some(&ended));
}

#[nuclei::test]
async fn a_source_told_to_watch_a_request_tells_its_end() {
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    shell.ready().await;
    let message = send(1, Some("s1"), &did("a"), "hello");
    shell.intend(message);
    shell
        .until(|update| matches!(update, Update::Turn { .. }))
        .await;
    let sent = sent_in(&node, "s1").await;
    node.update(&sent, r#"lifecycle_state: "dead""#).await;

    let fresh = open_shell(node.work());
    fresh.ready().await;
    for (session, read) in [("elsewhere", 0), ("s1", 1)] {
        let watched = [(sent.request_id.clone(), session.to_string())];
        let access = node.access();
        let rows = source::unended_requests(&access, OWNER, watched.into_iter().collect()).await;
        assert_eq!(rows.unwrap().len(), read, "{session}");
    }
    fresh.intend(Intent::Watch {
        session: "s1".to_string(),
        requests: vec![sent.request_id.clone()],
    });
    let ended = Update::Ended {
        session: "s1".to_string(),
        request: sent.request_id,
        ending: Ending::Expired,
    };
    let is_ended = |update: &Update| matches!(update, Update::Ended { .. });
    assert_eq!(fresh.until(is_ended).await.last(), Some(&ended));
}

#[nuclei::test]
async fn a_reply_streams_as_deltas() {
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    shell.ready().await;

    shell.intend(send(0, None, &did("a"), "hi"));
    let Update::Started { session, .. } = shell.next().await else {
        panic!("Started first");
    };
    let started = shell.next().await;
    let request = sent_in(&node, &session).await;
    assert_eq!(started, turn(&session, &request.request_id));
    first_send_rereads(&shell, &session).await;
    node.update(&request, &claimed(&request)).await;
    node.text(&request, 0, MessageRole::User, "hi").await;
    shell.until(is_item).await;

    node.flush(&request, 0, "Hel").await;
    let first = item(&session, reply("Hel", "m1", &request.request_id));
    assert_eq!(shell.until(is_item).await.last(), Some(&first));
    node.flush(&request, 1, "lo").await;
    let delta = |update: &Update| matches!(update, Update::Delta { .. });
    let more = Update::Delta {
        session: session.clone(),
        item: "m1".to_string(),
        text: "lo".to_string(),
        tone: Tone::Reply,
    };
    assert_eq!(shell.until(delta).await.last(), Some(&more));

    node.text(&request, 1, MessageRole::Assistant, "Hello")
        .await;
    node.update(&request, r#"lifecycle_state: "completed""#)
        .await;
    let done = ended(&session, &request.request_id);
    let turn_ended = |update: &Update| matches!(update, Update::TurnEnded { .. });
    let read = shell.until(turn_ended).await;
    assert_eq!(read.last(), Some(&done));
}

fn lists(update: &Update, session: &str) -> bool {
    matches!(update, Update::Sessions(sessions) if sessions.iter().any(|listed| listed.id == session))
}

/// A session's change names its scope, so the list shows a new session from a read of that
/// scope alone, while a read of the whole node is held.
#[nuclei::test]
async fn a_new_sessions_change_lists_it_from_its_scope() {
    let fake = FakeGraphql::start(ChatNode::new().await, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    fake.hold_node_reads(true);
    fake.node.session("s2", "a").await;
    fake.node.request("s2", "t2", "pending").await;
    fake.scope_changed("AgentSession", "s2", OWNER);

    shell.until(|update| lists(update, "s2")).await;
    fake.hold_node_reads(false);
}

/// A change that names no scope still reads the whole node, and the list shows what it read.
#[nuclei::test]
async fn an_unscoped_change_still_reads_the_node() {
    let fake = FakeGraphql::start(ChatNode::new().await, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    fake.hold_node_reads(true);
    let read = fake.node_reads();
    fake.node.session("s3", "a").await;
    fake.node.request("s3", "t3", "pending").await;
    fake.chat_changed("AgentSession");
    fake.posted(NODE_READ, read + 1).await;

    fake.hold_node_reads(false);
    shell.until(|update| lists(update, "s3")).await;
}

/// A scope holding a trigger-caused request does not derive from a read of the scope alone, so
/// a change in it reads the whole node before the turn it ends is told.
#[nuclei::test]
async fn a_scope_holding_a_trigger_caused_request_is_read_with_the_node() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let caused = r#"content: "work", caused_by_trigger_id: "trigger""#;
    node.request_with("s1", "t0", "pending", caused).await;
    let running = node.request("s1", "t1", "processing").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    open(&shell, "s1");
    shell.until(|update| is_rows_of(update, "s1")).await;

    fake.hold_node_reads(true);
    let read = fake.node_reads();
    let completed = r#"lifecycle_state: "completed""#;
    fake.node.update(&running, completed).await;
    fake.scope_changed("AgentRequest", "s1", OWNER);
    fake.posted(NODE_READ, read + 1).await;

    fake.hold_node_reads(false);
    let turn_ended = |update: &Update| matches!(update, Update::TurnEnded { .. });
    let read = shell.until(turn_ended).await;
    assert_eq!(read.last(), Some(&ended("s1", "t1")));
}

/// A read of the whole node that fails is read again after the back-off, so the list shows
/// the node's sessions, and a streak of failures is told once.
#[nuclei::test]
async fn a_failed_node_read_is_read_again() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let failed = std::sync::atomic::AtomicUsize::new(0);
    let script = move |query: &str| {
        let ordering = std::sync::atomic::Ordering::SeqCst;
        let fails = query.contains(NODE_READ) && failed.fetch_add(1, ordering) < 2;
        fails.then(|| json!({"errors": [{"message": "the node is restarting"}]}))
    };
    let fake = FakeGraphql::start(node, script).await;
    let shell = open_shell(fake.work());

    let told = shell.until(|update| lists(update, "s1")).await;
    let restarting = |update: &&Update| matches!(update, Update::Notice(notice) if notice.contains("the node is restarting"));
    assert_eq!(told.iter().filter(restarting).count(), 1, "{told:#?}");
}

/// A read of the whole node that an opening's newer read overtook publishes nothing, so a turn
/// the opening read as ended is not shown running again.
#[nuclei::test]
async fn a_node_read_an_opening_overtook_shows_nothing_older() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let running = node.request("s1", "t1", "processing").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    let mut older = fake.hold_answer(NODE_READ);
    fake.chat_changed("AgentSession");
    older.answered().await;
    fake.node
        .update(&running, r#"lifecycle_state: "completed""#)
        .await;
    fake.node.session("s2", "a").await;
    fake.node.request("s2", "t2", "pending").await;
    open(&shell, "s1");
    let mut told = shell.until(|update| is_opened(update, "s1")).await;
    drop(older);
    told.extend(shell.until(|update| lists(update, "s2")).await);

    assert!(!told.contains(&turn("s1", "t1")), "{told:#?}");
}

/// A read of a scope that an opening's read overtook reads the scope again, so the list shows
/// the session its change named.
#[nuclei::test]
async fn a_scope_read_an_opening_overtook_reads_the_scope_again() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    fake.node.session("s2", "a").await;
    fake.node.request("s2", "t2", "pending").await;
    let mut held = fake.hold_answer(SCOPE_READ);
    fake.scope_changed("AgentSession", "s2", OWNER);
    held.answered().await;
    open(&shell, "s1");
    shell.until(|update| is_opened(update, "s1")).await;
    drop(held);

    shell.until(|update| lists(update, "s2")).await;
}

/// An opening whose read a scope's read overtook shows the session from its own read, and
/// reads the node again, so the list shows the session too.
#[nuclei::test]
async fn an_opening_a_scope_read_overtook_shows_its_own_read() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    open(&shell, "s1");
    let background = |update: &Update| matches!(update, Update::Background { .. });
    shell.until(background).await;

    fake.node.session("s2", "a").await;
    fake.node.request("s2", "t2", "pending").await;
    fake.node.session("s3", "a").await;
    let said = fake.node.request("s3", "t3", "completed").await;
    fake.node.text(&said, 0, MessageRole::User, "hello").await;
    let mut scope = fake.hold_answer(SCOPE_READ);
    fake.scope_changed("AgentSession", "s2", OWNER);
    scope.answered().await;
    let mut opening = fake.hold_answer(NODE_READ);
    open(&shell, "s3");
    opening.answered().await;
    let lineage = fake.reads(LINEAGE_READ);
    drop(scope);
    fake.posted(LINEAGE_READ, lineage + 1).await;
    drop(opening);

    let opened = Update::Opened {
        session: "s3".to_string(),
        lines: vec![you("hello", "m0", "t3"), blank()],
    };
    let told = shell.until(|update| is_opened(update, "s3")).await;
    assert_eq!(told.last(), Some(&opened));
    shell.until(|update| lists(update, "s3")).await;
}

/// A trigger-caused request's change patches its row alone, so its end is told while a read of
/// the whole node is held.
#[nuclei::test]
async fn a_trigger_caused_requests_change_patches_its_row() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let caused = r#"content: "work", caused_by_trigger_id: "trigger""#;
    let running = node.request_with("s1", "t1", "processing", caused).await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    open(&shell, "s1");
    shell.until(|update| is_rows_of(update, "s1")).await;

    fake.hold_node_reads(true);
    fake.node
        .update(&running, r#"lifecycle_state: "completed""#)
        .await;
    let row = json!({
        "_docID": running.doc_id, "_deleted": false, "session_id": "s1",
        "requester_did": OWNER, "caused_by_trigger_id": "trigger",
    });
    let document = change_subscription("AgentRequest", Some(OWNER));
    fake.send_next(&document, "AgentRequest", row);

    let turn_ended = |update: &Update| matches!(update, Update::TurnEnded { .. });
    let read = shell.until(turn_ended).await;
    assert_eq!(read.last(), Some(&ended("s1", "t1")));
    fake.hold_node_reads(false);
}

/// A change to a session with a trigger-caused request reads that session's row again and keeps
/// the listed rows of the others.
#[nuclei::test]
async fn a_trigger_caused_sessions_change_rereads_its_row_alone() {
    let node = ChatNode::new().await;
    let caused = r#"content: "work", caused_by_trigger_id: "trigger""#;
    for session in ["s1", "s2"] {
        node.session(session, "a").await;
        node.request_with(session, &format!("t-{session}"), "processing", caused)
            .await;
    }
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell
        .until(|update| matches!(update, Update::Sessions(listed) if listed.len() == 2))
        .await;

    // `s1`'s new title is announced by no change, so only a read of every session would list it.
    for session in ["s1", "s2"] {
        let title = format!(r#"{{ text: "new {session}", source: "generated" }}"#);
        fake.node
            .run(&format!(
                r#"mutation {{ update_AgentSession(filter: {{ session_id: {{ _eq: "{session}" }} }}, input: {{ title: {title} }}) {{ _docID }} }}"#
            ))
            .await;
    }
    fake.scope_changed("AgentSession", "s2", OWNER);

    let named = |listed: &[gents_shell::source::Session], id: &str| {
        let session = listed.iter().find(|session| session.id == id);
        session.map(|session| session.name.clone())
    };
    let read = shell
        .until(|update| {
            matches!(update, Update::Sessions(listed) if named(listed, "s2").as_deref() == Some("new s2"))
        })
        .await;
    let Some(Update::Sessions(listed)) = read.last() else {
        panic!("the sessions last");
    };
    assert_ne!(named(listed, "s1").as_deref(), Some("new s1"));
    assert_eq!(listed.len(), 2);
    assert_eq!(
        fake.node_reads(),
        2,
        "the trigger-caused rows needed the node's"
    );
}

/// Sessions added, renamed, archived and given children, read while the other rows are kept, list
/// as a shell opened afterwards lists them. A session's parent never changes.
#[nuclei::test]
async fn kept_session_rows_list_as_a_fresh_read_does() {
    let node = ChatNode::new().await;
    let caused = r#"content: "work", caused_by_trigger_id: "trigger""#;
    let mut heads = Vec::new();
    for session in ["renamed", "archived", "parent"] {
        node.session(session, "a").await;
        let id = format!("t-{session}");
        heads.push(node.request_with(session, &id, "processing", caused).await);
    }
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell
        .until(|update| matches!(update, Update::Sessions(listed) if listed.len() == 3))
        .await;

    let update = |session: &str, input: Value| {
        let input = gents_protocol::graphql::graphql_input_literal(&input).unwrap();
        format!(
            r#"mutation {{ update_AgentSession(filter: {{ session_id: {{ _eq: "{session}" }} }}, input: {input}) {{ _docID }} }}"#
        )
    };
    let title = json!({ "title": { "text": "new name", "source": "generated" } });
    fake.node.run(&update("renamed", title)).await;
    let archived = json!({ "archived_at": "2026-11-05T12:00:00Z", "archive_revision": 1 });
    fake.node.run(&update("archived", archived)).await;
    fake.node.session("added", "b").await;
    fake.node
        .request_with("added", "t-added", "processing", caused)
        .await;
    fake.node.child(&heads[2], "child", "b").await;

    let fresh = open_shell(fake.node.work());
    let told = fresh
        .until(|update| matches!(update, Update::Sessions(_)))
        .await;
    let Some(Update::Sessions(expected)) = told.last().cloned() else {
        panic!("the sessions last");
    };
    let listed = expected.iter().map(|session| session.id.as_str());
    let mut listed = listed.collect::<Vec<_>>();
    listed.sort();
    assert_eq!(listed, ["added", "parent", "renamed"]);

    for session in ["renamed", "archived", "added", "parent"] {
        fake.scope_changed("AgentSession", session, OWNER);
    }
    fake.scope_changed("AgentSession", "child", agent_identity("a").did());
    shell
        .until(|update| matches!(update, Update::Sessions(listed) if *listed == expected))
        .await;
    assert!(
        fake.node_reads() > 1,
        "the trigger-caused rows needed the node's"
    );
}

/// A sent turn's own line, reply and end are read from its session's scope and transcript, so
/// they are told while a read of the whole node is held.
#[nuclei::test]
async fn a_sent_turn_shows_its_lines_without_a_node_read() {
    let fake = FakeGraphql::start(ChatNode::new().await, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    shell.intend(send(0, None, &did("a"), "hi"));
    let Update::Started { session, .. } = shell.next().await else {
        panic!("Started first");
    };
    let started = shell.next().await;
    let request = sent_in(&fake.node, &session).await;
    assert_eq!(started, turn(&session, &request.request_id));
    let requester = request.requester_did.clone().unwrap();
    let changed = |collection| fake.scope_changed(collection, &session, &requester);
    changed("AgentSession");
    changed("AgentRequest");
    first_send_rereads(&shell, &session).await;

    fake.hold_node_reads(true);
    fake.node.update(&request, &claimed(&request)).await;
    changed("AgentRequest");
    fake.node.text(&request, 0, MessageRole::User, "hi").await;
    fake.chat_changed("AgentMessage");
    fake.chat_changed("AgentOutputSegment");
    let said = item(&session, you("hi", "m0", &request.request_id));
    assert_eq!(shell.until(is_item).await.last(), Some(&said));

    fake.node.flush(&request, 0, "Hel").await;
    fake.chat_changed("AgentOutputSegment");
    let first = item(&session, reply("Hel", "m1", &request.request_id));
    assert_eq!(shell.until(is_item).await.last(), Some(&first));

    let completed = r#"lifecycle_state: "completed""#;
    fake.node.update(&request, completed).await;
    changed("AgentRequest");
    let turn_ended = |update: &Update| matches!(update, Update::TurnEnded { .. });
    let read = shell.until(turn_ended).await;
    assert_eq!(read.last(), Some(&ended(&session, &request.request_id)));
    fake.hold_node_reads(false);
}

fn interrupt(session: &str, turn: &str) -> Intent {
    Intent::Interrupt {
        session: session.to_string(),
        agent: did("b"),
        turn: turn.to_string(),
    }
}

#[nuclei::test]
async fn interrupt_stops_the_running_turn() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    node.request("s1", "t1", "processing").await;
    let shell = open_shell(node.work());
    shell.ready().await;

    shell.intend(interrupt("s1", "t1"));

    assert_eq!(shell.next().await, ended("s1", "t1"));
    assert!(node.interrupted("t1").await, "the request is interrupted");
}

/// The premise the shell's reply to a send rests on (`Update::reply`): the receipt of a send into
/// a session whose request runs names that request as the one it queued after.
#[nuclei::test]
async fn a_send_behind_a_running_request_is_received_as_queued_after_it() {
    let source = crate::request_helpers::goal_input_tests::fixture(true, true, None, None)
        .await
        .unwrap();
    source.admit(Default::default()).await.unwrap();
    source.claim("manual-task").await;
    let home = tempfile::tempdir().unwrap();
    let work = Work {
        endpoint: gents_host::test_support::user_endpoint(source.home.graphql(), &source.home.user),
        home: home.path().into(),
    };
    let access = work.access();
    let signer = crate::request_helpers::client_signer(&access).unwrap();
    let input = gents_protocol::operations::request::MessageSendInput {
        node_did: source.node_did.clone(),
        session_id: Some("chat".to_string()),
        agent_did: Some(source.agent_did.clone()),
        content: "and the docs".to_string(),
        ..Default::default()
    };

    let receipt = gents::operations::request::send(&access, &signer, input).await;

    let queue = receipt.unwrap().input.and_then(|input| input.queue);
    let after = queue.and_then(|queue| queue.queued_after_request_id);
    assert_eq!(after.as_deref(), Some("manual-task"));
}

/// The runtime booted as production boots it, its model reached at `backend`, and the shell's
/// source on it once its agent is ready.
struct Booted {
    home: gents::test_support::running_runtime::AgentRuntimeHome,
    runtime: gents::test_support::running_runtime::BootedRuntime,
    shell: Shell,
    agent: String,
    _keys: tempfile::TempDir,
}

impl Booted {
    async fn start(name: &str, backend: &str) -> Booted {
        use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
        let status = gents_inference::backends::registry::HEALTHY_PROBE_STATUS;
        let home = AgentRuntimeHome::start(name, None, backend, 1, status).await;
        let runtime = BootedRuntime::boot(&home, Default::default()).await;
        let keys = tempfile::tempdir().unwrap();
        let graphql = home.home.graphql_endpoint();
        let work = Work {
            endpoint: gents_host::test_support::user_endpoint(graphql, &home.home.user),
            home: keys.path().into(),
        };
        let launch = Launch {
            node: Some(runtime.node_did()),
            ..Default::default()
        };
        let shell = open_shell_with(Ok(work), launch);
        let agent = home.binding.agent_did.clone();
        let ready = |update: &Update| match update {
            Update::Agents(agents) => agents
                .iter()
                .any(|shown| shown.id == agent && shown.ready == Readiness::Ready),
            _ => false,
        };
        shell.until(ready).await;
        Booted {
            home,
            runtime,
            shell,
            agent,
            _keys: keys,
        }
    }

    /// Sends `text` from tab 1 into `session`, a new one when none, and returns the session.
    async fn send(&self, session: Option<&str>, text: &str) -> (String, String) {
        let sent = send(1, session, &self.agent, text);
        let request = request_of(&sent);
        self.shell.intend(sent);
        let Some(session) = session else {
            let told = self
                .shell
                .until(|update| matches!(update, Update::Started { .. }));
            let Some(Update::Started { session, .. }) = told.await.pop() else {
                unreachable!("until ends on Started");
            };
            return (session, request);
        };
        (session.to_string(), request)
    }

    /// Reads updates through `session`'s next queue that `wanted` matches, and returns it.
    async fn queue_when<F>(&self, session: &str, wanted: F) -> Vec<gents_shell::source::Queued>
    where
        F: Fn(&[gents_shell::source::Queued]) -> bool,
    {
        let told = self.shell.until(|update| {
            matches!(update, Update::Queue { session: at, entries } if at == session && wanted(entries))
        });
        match told.await.pop() {
            Some(Update::Queue { entries, .. }) => entries,
            other => unreachable!("until ends on a queue: {other:?}"),
        }
    }

    async fn close(self) {
        self.shell.close().await;
        self.runtime.shutdown().await.unwrap();
        drop(self.home);
    }
}

/// A message sent while a turn runs is told as queued in its session, steering nothing, until
/// its own turn takes it.
#[nuclei::test]
async fn a_message_sent_during_a_turn_is_told_as_queued_until_it_runs() {
    let backend =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .start()
            .unwrap();
    let first = backend.hold("hold the first turn");
    let booted = Booted::start("shell-queue-told", backend.endpoint()).await;
    let (session, _) = booted.send(None, "hold the first turn").await;
    first.entered().await;

    let (_, request) = booted.send(Some(&session), "and the docs").await;

    let entries = booted
        .queue_when(&session, |entries| !entries.is_empty())
        .await;
    let shown: Vec<_> = entries
        .iter()
        .map(|entry| {
            (
                entry.request_id.as_str(),
                entry.text.as_str(),
                entry.steering,
            )
        })
        .collect();
    assert_eq!(shown, [(request.as_str(), "and the docs", false)]);
    first.release();
    booted.queue_when(&session, <[_]>::is_empty).await;
    booted.close().await;
}

/// A queued message is rewritten, steered and removed through the source; a change to a
/// message the queue no longer holds is refused and told.
#[nuclei::test]
async fn a_queued_message_is_rewritten_steered_and_removed() {
    use gents_shell::source::QueueChange;
    let backend =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .start()
            .unwrap();
    let first = backend.hold("hold the first turn");
    let booted = Booted::start("shell-queue-change", backend.endpoint()).await;
    let (session, _) = booted.send(None, "hold the first turn").await;
    first.entered().await;
    booted.send(Some(&session), "and the docs").await;
    booted.send(Some(&session), "and the lint").await;
    let entries = booted
        .queue_when(&session, |entries| entries.len() == 2)
        .await;
    let (docs, lint) = (
        entries[0].request_doc_id.clone(),
        entries[1].request_doc_id.clone(),
    );
    let change = |request_doc_id: &str, change| Intent::ChangeQueued {
        tab: 1,
        session: session.clone(),
        request_doc_id: request_doc_id.to_string(),
        change,
    };

    let rewrite = QueueChange::Rewrite("and the changelog".to_string());
    booted.shell.intend(change(&lint, rewrite));
    let rewritten = |entries: &[gents_shell::source::Queued]| {
        entries
            .iter()
            .any(|entry| entry.text == "and the changelog")
    };
    let entries = booted.queue_when(&session, rewritten).await;
    let changelog = entries[1].request_doc_id.clone();

    booted.shell.intend(change(&docs, QueueChange::SteerNow));
    let steering = |entries: &[gents_shell::source::Queued]| {
        entries
            .iter()
            .any(|entry| entry.text == "and the docs" && entry.steering)
    };
    booted.queue_when(&session, steering).await;

    booted.shell.intend(change(&changelog, QueueChange::Remove));
    let removed = |entries: &[gents_shell::source::Queued]| {
        !entries.is_empty()
            && entries
                .iter()
                .all(|entry| entry.text != "and the changelog")
    };
    booted.queue_when(&session, removed).await;

    booted.shell.intend(change(&changelog, QueueChange::Remove));
    let refused = |update: &Update| {
        matches!(
            update,
            Update::QueueChangeFailed {
                tab: 1,
                change: QueueChange::Remove,
                ..
            }
        )
    };
    booted.shell.until(refused).await;
    first.release();
    booted.queue_when(&session, <[_]>::is_empty).await;
    booted.close().await;
}

/// A message sent to steer waits, steering, for the running turn's next step.
#[nuclei::test]
async fn a_message_sent_to_steer_waits_steering_for_the_turn() {
    let backend =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder("default")
            .start()
            .unwrap();
    let first = backend.hold("hold the first turn");
    let booted = Booted::start("shell-queue-steer", backend.endpoint()).await;
    let (session, _) = booted.send(None, "hold the first turn").await;
    first.entered().await;
    booted.shell.intend(Intent::Send {
        tab: 1,
        session: Some(session.clone()),
        agent: booted.agent.clone(),
        text: "and the docs".to_string(),
        request: uuid::Uuid::new_v4().to_string(),
        images: Vec::new(),
        steer: true,
    });
    let steering = |entries: &[gents_shell::source::Queued]| {
        entries
            .iter()
            .any(|entry| entry.text == "and the docs" && entry.steering)
    };
    booted.queue_when(&session, steering).await;
    first.release();
    booted.queue_when(&session, <[_]>::is_empty).await;
    booted.close().await;
}

/// Stopping exactly the tab's turn leaves another client's newer turn running.
#[nuclei::test]
async fn interrupt_clears_a_turn_that_has_ended_without_stopping_another() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    node.request("s1", "t1", "completed").await;
    node.request("s1", "t2", "processing").await;
    let shell = open_shell(node.work());
    shell.ready().await;

    shell.intend(interrupt("s1", "t1"));

    assert_eq!(shell.next().await, ended("s1", "t1"));
    for request in ["t1", "t2"] {
        assert!(!node.interrupted(request).await, "{request}");
    }
}

#[nuclei::test]
async fn a_refused_send_becomes_a_start_failure_in_the_owners_words() {
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    shell.ready().await;
    let agent = escape_graphql_string(&did("a"));
    node.run(&format!(
        r#"mutation {{ update_Agent(filter: {{ agent_did: {{ _eq: "{agent}" }} }}, input: {{ enabled: false }}) {{ _docID }} }}"#
    ))
    .await;

    let refused_send = send(3, Some("s1"), &did("a"), "hi");
    let request = Some(request_of(&refused_send));
    shell.intend(refused_send);

    // A failure the tab is told of, naming the message, so it stops showing the turn as
    // running and marks the message not sent.
    let refused = Update::StartFailed {
        tab: 3,
        request,
        message: format!(
            "agent {} is not one enabled Agent of node {OWNER}\nNext: gents config agent list",
            did("a")
        ),
    };
    let read = shell
        .until(|update| matches!(update, Update::StartFailed { .. }))
        .await;
    assert_eq!(read.last(), Some(&refused));
    let unknown_send = send(4, Some("s1"), "did:key:z:nobody", "hi");
    let request = Some(request_of(&unknown_send));
    shell.intend(unknown_send);
    let unknown = Update::StartFailed {
        tab: 4,
        message: "agent did:key:z:nobody is not open in this shell".to_string(),
        request,
    };
    let read = shell
        .until(|update| matches!(update, Update::StartFailed { .. }))
        .await;
    assert_eq!(read.last(), Some(&unknown));
}

fn shown_skill(id: &str, name: &str, about: &str) -> Skill {
    Skill {
        id: id.to_string(),
        name: name.to_string(),
        about: about.to_string(),
    }
}

fn is_skills(update: &Update) -> bool {
    matches!(update, Update::Skills { .. })
}

/// `node_settings_of(did)` with agent `a` on context `main`, which lists `commit`, `review` and
/// `gents::data`, and agent `b` on no context. `old` is listed too, and turned off.
fn skill_settings(did: &str) -> Value {
    let mut config = node_settings_of(did);
    config["default_agent_selection"] = json!({ "node_did": did, "default_agent_did": "a" });
    config["contexts"] = json!([
        { "node_did": did, "context_id": "main", "skill_ids": ["commit", "review", "gents::data", "old"] },
    ]);
    let skills = config["skills"].as_array_mut().unwrap();
    skills.push(json!({ "node_did": did, "skill_id": "commit", "name": "commit", "description": "Writes commits" }));
    skills.push(json!({ "node_did": did, "skill_id": "gents::data", "name": "tables", "description": "Builds tables" }));
    skills.push(json!({ "node_did": did, "skill_id": "old", "name": "old", "description": "Retired", "enabled": false }));
    let agent = |id: &str| json!({ "node_did": did, "agent_did": id, "display_name": id, "inference_profile_id": "profile" });
    let mut a = agent("a");
    a["context_id"] = json!("main");
    config["agents"]
        .as_array_mut()
        .unwrap()
        .extend([a, agent("b")]);
    config
}

/// The shell on a node served with `skill_settings`, as on a home `gents init` set up.
struct OnNode {
    shell: Shell,
    node: Arc<defra_node::Node>,
    work: Work,
}

async fn on_node() -> OnNode {
    let (node, work, _home) = served(skill_settings(OWNER)).await;
    let runtime = ConfigAccess::local_as(node.clone(), ::identity::Did::new(OWNER).unwrap());
    publish_ready(&runtime, &["a", "b"]).await;
    let shell = open_shell(work.clone());
    shell.ready().await;
    OnNode { shell, node, work }
}

fn read_skills(agent: &str) -> Intent {
    Intent::ReadSkills {
        agent: agent.to_string(),
    }
}

#[nuclei::test]
async fn skills_list_only_what_the_agents_context_allows_and_is_on() {
    let on = on_node().await;

    on.shell.intend(read_skills(&did("a")));
    let told = on.shell.until(is_skills).await;

    let allowed = Update::Skills {
        agent: did("a"),
        skills: vec![
            shown_skill("commit", "commit", "Writes commits"),
            shown_skill("review", "review", "review"),
            shown_skill("gents::data", "data", "Builds tables"),
        ],
    };
    assert_eq!(told.last(), Some(&allowed));
    on.shell.close().await;
    on.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn an_agent_with_no_context_offers_no_skills() {
    let on = on_node().await;

    on.shell.intend(read_skills(&did("b")));
    let told = on.shell.until(is_skills).await;

    let none = Update::Skills {
        agent: did("b"),
        skills: Vec::new(),
    };
    assert_eq!(told.last(), Some(&none));
    on.shell.close().await;
    on.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_skill_turn_sends_the_listed_skill() {
    let on = on_node().await;
    let send = |session: &str, skill: &str, text: &str| Intent::SendSkill {
        tab: 7,
        session: Some(session.to_string()),
        agent: did("a"),
        skill: skill.to_string(),
        text: text.to_string(),
        images: Vec::new(),
    };
    let is_turn = |update: &Update| matches!(update, Update::Turn { .. });

    on.shell.intend(read_skills(&did("a")));
    on.shell.until(is_skills).await;
    on.shell.intend(send("s1", "commit", "fix it"));
    on.shell.until(is_turn).await;
    on.shell.intend(send("s2", "commit", ""));
    on.shell.until(is_turn).await;
    on.shell.intend(send("s4", "gents::data", "build"));
    on.shell.until(is_turn).await;
    on.shell.intend(send("s3", "nope", "fix it"));
    let missed = on
        .shell
        .until(|update| matches!(update, Update::StartFailed { .. }))
        .await;

    let unknown = Update::StartFailed {
        tab: 7,
        message: "unknown skill /nope".to_string(),
        request: None,
    };
    assert_eq!(missed.last(), Some(&unknown));
    let access = on.work.access();
    let sent = [
        ("s1", "fix it", "commit"),
        ("s2", "", "commit"),
        ("s4", "build", "gents::data"),
    ];
    for (session, content, skill) in sent {
        let query = format!(
            r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ content input }} }}"#
        );
        let requests = access.execute(&query).await.unwrap();
        let request = &requests["data"]["AgentRequest"][0];
        assert_eq!(request["content"], json!(content), "{requests}");
        let input: gents_protocol::request_input::RequestInput =
            serde_json::from_value(request["input"].clone()).unwrap();
        assert_eq!(input.selected_skill_ids, [skill]);
    }
    on.shell.close().await;
    on.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn yolo_shell_sends_unrestricted_run_only_for_its_engineer_agent() {
    let node = ChatNode::new().await;
    let work = node.work();
    let engineer = did("a");
    let sibling = did("b");
    let shell = open_shell_with(
        Ok(work.clone()),
        Launch {
            agent: Some(&engineer),
            unrestricted_agent: Some(&engineer),
            ..Launch::default()
        },
    );
    shell
        .until(|update| matches!(update, Update::Agents(_)))
        .await;
    let is_turn = |update: &Update| matches!(update, Update::Turn { .. });

    shell.intend(Intent::Send {
        tab: 1,
        session: Some("yolo-engineer".into()),
        agent: engineer.clone(),
        text: "run as engineer".into(),
        request: uuid::Uuid::new_v4().to_string(),
        images: Vec::new(),
        steer: false,
    });
    shell.until(is_turn).await;

    shell.intend(Intent::Send {
        tab: 2,
        session: Some("sibling-normal".into()),
        agent: sibling.clone(),
        text: "run as sibling".into(),
        request: uuid::Uuid::new_v4().to_string(),
        images: Vec::new(),
        steer: false,
    });
    shell.until(is_turn).await;

    let access = work.access();
    for (session, expected_unrestricted) in [("yolo-engineer", true), ("sibling-normal", false)] {
        let query = format!(
            r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ agent_did input }} }}"#
        );
        let rows = access.execute(&query).await.unwrap();
        let row = &rows["data"]["AgentRequest"][0];
        let input: gents_protocol::request_input::RequestInput = if row["input"].is_null() {
            Default::default()
        } else {
            serde_json::from_value(row["input"].clone()).unwrap()
        };
        assert_eq!(input.unrestricted_run, expected_unrestricted, "{rows}");
    }
    shell.close().await;
    node._node.shutdown().await.expect("node shutdown");
}

/// Drives an image drop, pasted or typed, through the source and checks the attachment sent.
async fn a_dropped_image_path_is_attached(pasted: &str, typed: bool, name: &str) {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    let (mut app, intended) = connected_app();
    let ready = |update: &Update| matches!(update, Update::Background { .. });
    shell.apply_through(&mut app, ready).await;

    let png = [
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', 0, 0, 0, 13,
    ];
    match typed {
        true => {
            for c in pasted.chars() {
                let modifiers = if c.is_uppercase() {
                    KeyModifiers::SHIFT
                } else {
                    KeyModifiers::NONE
                };
                app.handle(Event::Key(KeyEvent::new(KeyCode::Char(c), modifiers)));
            }
        }
        false => app.handle(Event::Paste(pasted.to_string())),
    }
    let read = loop {
        let intent = intended.recv_timeout(WAIT).expect("the app's intent");
        if matches!(intent, Intent::ReadImage { .. }) {
            break intent;
        }
    };
    assert!(
        matches!(&read, Intent::ReadImage { path: Some(path), .. } if path.ends_with(name)),
        "{read:?}"
    );
    shell.intend(read);
    shell
        .apply_through(&mut app, |update| {
            matches!(update, Update::ImageRead { .. })
        })
        .await;
    assert_eq!(app.tabs[0].input.text(), "[Image #1]");

    app.handle(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )));
    let send = loop {
        let intent = intended.recv_timeout(WAIT).expect("the app's intent");
        if matches!(intent, Intent::Send { .. }) {
            break intent;
        }
    };
    shell.intend(send);
    shell
        .apply_through(&mut app, |update| matches!(update, Update::Turn { .. }))
        .await;
    assert_eq!(
        app.tabs[0].lines[0].text, "[Image #1]",
        "the sent message shows the badge, not the dropped path"
    );
    let session = app.tabs[0].session.clone().expect("the new session");
    let request = sent_in(&node, &session).await;
    assert_eq!(request.content.as_deref(), Some("[Image #1]"));
    let input = request.input.expect("the request input");
    let sent = gents_protocol::request_input::RequestAttachment::from_bytes(name, &png);
    let sent = sent.unwrap().freeze().unwrap();
    assert_eq!(input.attachments, [sent.reference().clone()]);
    shell.close().await;
    node._node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_herdr_dropped_image_path_is_sent_as_the_requests_attachment() {
    let folder = tempfile::tempdir().unwrap();
    let drops = folder.path().join("herdr-drops");
    std::fs::create_dir_all(&drops).unwrap();
    let name = "1797563781057-Screenshot 2026-12-17 at 10.16.19 PM.png";
    let path = drops.join(name);
    let png = [
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', 0, 0, 0, 13,
    ];
    std::fs::write(&path, png).unwrap();
    let pasted = format!("'{}' ", path.display());
    a_dropped_image_path_is_attached(&pasted, false, name).await;
}

#[nuclei::test]
async fn a_backslash_escaped_dropped_image_path_is_sent_as_the_requests_attachment() {
    let folder = tempfile::tempdir().unwrap();
    let drops = folder.path().join("herdr-drops");
    std::fs::create_dir_all(&drops).unwrap();
    let name = "1797563781057-Screenshot 2026-12-17 at 10.16.19 PM.png";
    let path = drops.join(name);
    let png = [
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', 0, 0, 0, 13,
    ];
    std::fs::write(&path, png).unwrap();
    let pasted = format!("{} ", path.display().to_string().replace(' ', "\\ "));
    a_dropped_image_path_is_attached(&pasted, false, name).await;
}

#[nuclei::test]
async fn a_typed_dropped_image_path_is_sent_as_the_requests_attachment() {
    let folder = tempfile::tempdir().unwrap();
    let drops = folder.path().join("herdr-drops");
    std::fs::create_dir_all(&drops).unwrap();
    let name = "1797563781057-Screenshot 2026-12-17 at 10.16.19 PM.png";
    let path = drops.join(name);
    let png = [
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', 0, 0, 0, 13,
    ];
    std::fs::write(&path, png).unwrap();
    let pasted = format!("'{}' ", path.display());
    a_dropped_image_path_is_attached(&pasted, true, name).await;
}

#[nuclei::test]
async fn a_pasted_image_path_is_sent_as_the_requests_attachment() {
    let node = ChatNode::new().await;
    let work = node.work();
    let shell = open_shell(work.clone());
    shell
        .until(|update| matches!(update, Update::Agents(_)))
        .await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("shot.png");
    let png = [
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', 0, 0, 0, 13,
    ];
    std::fs::write(&path, png).unwrap();
    shell.intend(Intent::ReadImage {
        tab: 1,
        path: Some(path.display().to_string()),
    });
    let read = shell
        .until(|update| matches!(update, Update::ImageRead { .. }))
        .await;
    let Some(Update::ImageRead {
        image: Ok(image), ..
    }) = read.last().cloned()
    else {
        panic!("{read:?}");
    };
    shell.intend(Intent::Send {
        tab: 1,
        session: Some("with-image".into()),
        agent: did("a"),
        text: "what is [Image #1]".into(),
        request: uuid::Uuid::new_v4().to_string(),
        images: vec![image],
        steer: false,
    });
    shell
        .until(|update| matches!(update, Update::Turn { .. }))
        .await;
    let query = r#"{ AgentRequest(filter: { session_id: { _eq: "with-image" } }) { input } }"#;
    let rows = work.access().execute(query).await.unwrap();
    let input: gents_protocol::request_input::RequestInput =
        serde_json::from_value(rows["data"]["AgentRequest"][0]["input"].clone()).unwrap();
    let sent = gents_protocol::request_input::RequestAttachment::from_bytes("shot.png", &png);
    let sent = sent.unwrap().freeze().unwrap();
    assert_eq!(input.attachments, [sent.reference().clone()], "{rows}");
    shell.close().await;
    node._node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_recall_reads_back_the_images_its_request_holds() {
    let node = ChatNode::new().await;
    let shell = open_shell(node.work());
    shell
        .until(|update| matches!(update, Update::Agents(_)))
        .await;
    let png = [
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', 0, 0, 0, 13,
    ];
    let attachment =
        gents_protocol::request_input::RequestAttachment::from_bytes("shot.png", &png).unwrap();
    let image = gents_shell::source::Image {
        name: attachment.name,
        media_type: attachment.media_type,
        data: attachment.data,
    };
    let request = uuid::Uuid::new_v4().to_string();
    shell.intend(Intent::Send {
        tab: 1,
        session: Some("with-image".into()),
        agent: did("a"),
        text: "what is [Image #1]".into(),
        request: request.clone(),
        images: vec![image.clone()],
        steer: false,
    });
    shell
        .until(|update| matches!(update, Update::Turn { .. }))
        .await;
    let read_from = |session: &str| Intent::ReadSentImages {
        tab: 1,
        session: session.into(),
        request: request.clone(),
    };
    shell.intend(read_from("elsewhere"));
    let read = shell
        .until(|update| matches!(update, Update::SentImages { .. }))
        .await;
    assert!(
        matches!(read.last(), Some(Update::SentImages { images: Ok(images), .. }) if images.is_empty())
    );
    shell.intend(read_from("with-image"));
    let read = shell
        .until(|update| matches!(update, Update::SentImages { .. }))
        .await;
    let Some(Update::SentImages { images, .. }) = read.last().cloned() else {
        panic!("{read:?}");
    };
    assert_eq!(images, Ok(vec![image]));
    shell.close().await;
    node._node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn an_old_runtime_refuses_an_image_before_it_is_sent() {
    let node = ChatNode::new().await;
    let fake = FakeGraphql::start(node, |query| {
        (query == "/status")
            .then(|| json!({ "node_did": OWNER, "request_input_contract_version": 3 }))
    })
    .await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    shell.intend(Intent::Send {
        tab: 1,
        session: Some("with-image".into()),
        agent: did("a"),
        text: "what is [Image #1]".into(),
        request: uuid::Uuid::new_v4().to_string(),
        images: vec![gents_shell::source::Image {
            name: "shot.png".into(),
            media_type: "image/png".into(),
            data: "iVBORw0KGgo=".into(),
        }],
        steer: false,
    });
    let told = shell
        .until(|update| matches!(update, Update::StartFailed { .. }))
        .await;
    let Some(Update::StartFailed { message, .. }) = told.last() else {
        panic!("{told:?}");
    };
    assert_eq!(
        message,
        "fixture runs an older version of Gents that cannot take files from this app. Update Gents there, then retry."
    );
    let sent = fake.node.run("{ AgentRequest { _docID } }").await;
    assert_eq!(sent["AgentRequest"], json!([]));
    shell.close().await;
    fake.node._node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_failed_skills_read_leaves_no_rows_to_show_or_send() {
    let node = ChatNode::new().await;
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let read = reads.clone();
    let fake = FakeGraphql::start(node, move |query| {
        let skills = query.contains("Skill(") && !query.contains("DesktopSnapshot");
        match skills && read.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
            true => Some(
                json!({ "data": null, "errors": [{ "message": "the skills are unreadable" }] }),
            ),
            false => None,
        }
    })
    .await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    shell.intend(read_skills(&did("a")));
    shell.until(is_skills).await;
    shell.intend(read_skills(&did("a")));
    let told = shell.until(is_skills).await;
    shell.intend(Intent::SendSkill {
        tab: 7,
        session: Some("s1".to_string()),
        agent: did("a"),
        skill: "review".to_string(),
        text: String::new(),
        images: Vec::new(),
    });
    let missed = shell
        .until(|update| matches!(update, Update::StartFailed { .. }))
        .await;

    let notice = told.iter().find_map(|update| match update {
        Update::Notice(notice) => Some(notice),
        _ => None,
    });
    assert!(
        notice.is_some_and(|notice| notice.contains("the skills are unreadable")),
        "{told:?}"
    );
    let cleared = Update::Skills {
        agent: did("a"),
        skills: Vec::new(),
    };
    assert_eq!(told.last(), Some(&cleared));
    let unknown = Update::StartFailed {
        tab: 7,
        message: "unknown skill /review".to_string(),
        request: None,
    };
    assert_eq!(missed.last(), Some(&unknown));
}

fn set_goal(agent: &str, session: Option<&str>, objective: &str) -> Intent {
    Intent::SetGoal {
        tab: 7,
        session: session.map(str::to_string),
        agent: agent.to_string(),
        objective: objective.to_string(),
    }
}

/// A goal set opens its session, whose rows end the opening; a refused one fails the tab's
/// start.
fn is_goal_answer(update: &Update) -> bool {
    matches!(update, Update::Running { .. } | Update::StartFailed { .. })
}

#[nuclei::test]
async fn a_goal_starts_with_its_objective_as_the_sessions_next_message() {
    let on = on_node().await;

    on.shell.intend(set_goal(&did("a"), Some("s1"), "ship it"));
    let told = on.shell.until(is_goal_answer).await;

    let opened = told.iter().position(|update| is_opened(update, "s1"));
    let running = told
        .iter()
        .position(|update| matches!(update, Update::Turn { session, .. } if session == "s1"));
    assert!(
        running
            .zip(opened)
            .is_some_and(|(running, opened)| running < opened),
        "its request runs as the session's turn: {told:?}"
    );
    let access = on.work.access();
    let goals = access
        .execute(r#"{ Goal(filter: { session_id: { _eq: "s1" } }) { objective assignment_root_request_doc_id } }"#)
        .await
        .unwrap();
    let goals = goals["data"]["Goal"].as_array().unwrap();
    assert_eq!(goals.len(), 1, "{goals:?}");
    assert_eq!(goals[0]["objective"], "ship it");
    let root = goals[0]["assignment_root_request_doc_id"].as_str().unwrap();
    let query = format!(
        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ content session_id }} }}"#,
        escape_graphql_string(root)
    );
    let requests = access.execute(&query).await.unwrap();
    let request = &requests["data"]["AgentRequest"][0];
    assert_eq!(
        (&request["content"], &request["session_id"]),
        (&json!("ship it"), &json!("s1")),
        "{requests}"
    );
    on.shell.close().await;
    on.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_goal_with_no_session_starts_one_first() {
    let on = on_node().await;

    on.shell.intend(set_goal(&did("a"), None, "ship it"));
    let mut told = on.shell.until(is_goal_answer).await;
    told.extend(
        on.shell
            .until(|update| matches!(update, Update::Sessions(_)))
            .await,
    );

    let Some(Update::Started { tab: 7, session }) = told.first().cloned() else {
        panic!("{told:?}");
    };
    let opened = told.iter().position(|update| is_opened(update, &session));
    let lists_new = |update: &Update| match update {
        Update::Sessions(sessions) => sessions.iter().any(|listed| listed.id == session),
        _ => false,
    };
    let listed = told.iter().position(lists_new);
    assert!(
        opened
            .zip(listed)
            .is_some_and(|(opened, listed)| opened < listed),
        "the new session joins the list: {told:?}"
    );
    on.shell.close().await;
    on.node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_refused_goal_shows_the_owners_reason() {
    let on = on_node().await;
    on.shell.intend(set_goal(&did("a"), Some("s1"), "ship it"));
    let first = on.shell.until(is_goal_answer).await;
    assert!(
        matches!(first.last(), Some(Update::Running { .. })),
        "the first goal is set: {first:?}"
    );

    on.shell
        .intend(set_goal(&did("a"), Some("s1"), "ship more"));
    let told = on
        .shell
        .until(|update| matches!(update, Update::Opened { .. } | Update::StartFailed { .. }))
        .await;

    let Some(Update::StartFailed {
        tab: 7, message, ..
    }) = told.last()
    else {
        panic!("{told:?}");
    };
    let agent = did("a");
    let access = on.work.access();
    let create =
        crate::request_helpers::goal_request(&access, OWNER, "s1", &agent, "ship more", None);
    let create = create.await.unwrap();
    let input = gents_protocol::operations::goal::GoalStartInput {
        session_id: "s1".to_owned(),
        objective: "ship more".to_owned(),
        token_budget: None,
    };
    let owner = gents_observe::operations::goal::start(&access, OWNER, &input, &create);
    let owner = anyhow::Error::from(owner.await.unwrap_err());
    assert_eq!(*message, format!("Couldn’t set the goal: {owner:#}"));
    on.shell.close().await;
    on.node.shutdown().await.expect("node shutdown");
}

/// The chat streams over the feed, so its end leaves the shell nothing to show: it is lost.
#[nuclei::test]
async fn a_lost_feed_names_the_next_step() {
    let node = ChatNode::new().await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    fake.end_streams(is_chat);

    let lost = "runtime closed: check `gents status`, then reopen the shell";
    let read = shell
        .until(|update| matches!(update, Update::Connection(_)))
        .await;
    assert_eq!(
        read.last(),
        Some(&Update::Connection(Connection::Lost(lost.to_string())))
    );
}

#[nuclei::test]
async fn a_broken_feed_names_its_error() {
    let node = ChatNode::new().await;
    let fake = FakeGraphql::start(node, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    fake.break_streams(is_chat);

    let read = shell
        .until(|update| matches!(update, Update::Connection(_)))
        .await;
    let Some(Update::Connection(Connection::Lost(lost))) = read.last() else {
        panic!("{read:?}");
    };
    assert!(
        lost.starts_with("runtime closed: check `gents status`, then reopen the shell (")
            && lost.ends_with(')'),
        "{lost}"
    );
}

/// The status bar clips on the right, so the next step leads.
#[test]
fn the_status_bar_shows_the_whole_next_step_of_a_closed_connection() {
    let error = "IO error: Connection reset by peer (os error 54)".to_string();
    let lost = source::closed(Some(error));
    for width in [70, 80] {
        let (intents, _intended) = std::sync::mpsc::channel();
        let mut app = App::connected(KeySet::Vim, width, 36, intents);
        app.apply(Update::Connection(Connection::Lost(lost.clone())));
        let area = Rect::new(0, 0, width, 1);
        let mut status = Buffer::empty(area);
        gents_shell::draw::status::draw(&app, area, &mut status);
        let shown: String = (0..width).map(|x| status[(x, 0)].symbol()).collect();
        let next = "runtime closed: check `gents status`, then reopen the shell";
        assert!(shown.contains(next), "{width}: {shown}");
    }
}

#[nuclei::test]
async fn an_unreadable_runtime_is_lost_before_anything_is_read() {
    let off = "no runtime recorded".to_string();
    let shell = open_shell_with(Err(off), Launch::default());

    let lost = "no runtime: check `gents status`, then reopen the shell (no runtime recorded)";
    assert_eq!(
        shell.next().await,
        Update::Connection(Connection::Lost(lost.to_string()))
    );
    let unanswering = Work {
        endpoint: user_endpoint("http://127.0.0.1:1/api/v0/graphql"),
        home: std::path::PathBuf::new(),
    };
    let shell = open_shell(unanswering);
    let update = shell.next().await;
    let Update::Connection(Connection::Lost(lost)) = &update else {
        panic!("{update:?}");
    };
    assert!(
        lost.starts_with("no runtime: check `gents status`, then reopen the shell ("),
        "{lost}"
    );
}

/// A repository in a new folder, on branch `trunk`.
fn repository() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    gents_session::workspace::init_test_repo(repo.path(), &["-b", "trunk"]);
    git(repo.path(), &["commit", "--allow-empty", "-m", "start"]);
    repo
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[nuclei::test]
async fn the_branch_comes_from_the_working_tree() {
    let repo = repository();
    let node = ChatNode::new().await;
    let opened = Launch {
        tree: Some(repo.path().into()),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), opened);

    assert!(matches!(shell.next().await, Update::Agents(_)));
    assert_eq!(shell.next().await, Update::Connection(Connection::Ready));
    let branch = Update::Branch("trunk".to_string());
    // `next` panics when nothing more arrives within its wait.
    while shell.next().await != branch {}
}
/// An initialized home whose recorded runtime serves GraphQL at `graphql`, signed by `key` when
/// one is given.
pub(super) fn home_serving(
    graphql: &str,
    key: Option<&std::path::Path>,
) -> (tempfile::TempDir, String) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().to_string_lossy().into_owned();
    let node_did = match key {
        Some(key) => {
            let identity = gents_store::identity::KeyIdentity::load_or_create(key, None).unwrap();
            let did = gents_store::identity::NodeIdentity::did(&identity).to_string();
            gents_service::home_state::write_init_config(
                home.path(),
                &gents_service::state::StoredInitConfig {
                    home: path.clone(),
                    node_name: "fixture".into(),
                    node_did: did.clone(),
                    key_path: Some(key.to_string_lossy().into_owned()),
                    identity_backend: None,
                    keychain_label: None,
                    secure_enclave_label: None,
                    tool_package: None,
                    tool_ceiling: gents_service::args::ToolCeilingArg::MetaOnly,
                    tool_root: None,
                    store_encryption: None,
                    document_acp: Default::default(),
                    client_identity: None,
                    registry: None,
                },
            )
            .unwrap();
            did
        }
        None => OWNER.to_string(),
    };
    gents_service::home_state::write_runtime_state(
        home.path(),
        &gents_service::state::StoredRuntimeState {
            home: path,
            graphql: graphql.to_string(),
            node_name: "fixture".into(),
            node_did: node_did.clone(),
            default_agent_did: "a".into(),
            p2p_transport: "none".into(),
            p2p_peer_id: None,
            p2p_listen_addresses: Vec::new(),
            p2p_admission: None,
            p2p_hub_count: 0,
        },
    )
    .unwrap();
    (home, node_did)
}

#[nuclei::test]
async fn work_for_signs_as_this_clis_user() {
    let graphql = "http://127.0.0.1:39999/api/v0/graphql";
    let (home, _) = home_serving(graphql, None);
    let user = gents_host::test_support::cli_user().await;

    let work = work::work_for(home.path())
        .await
        .expect("this CLI's User signs");

    assert_eq!(work.access().actor_did().as_deref(), Some(user.did()));
}

/// With no runtime recorded there is nothing to read, so the shell has nothing to show.
#[nuclei::test]
async fn work_for_turns_off_with_no_runtime_recorded() {
    let bare = tempfile::tempdir().unwrap();
    let off = work::work_for(bare.path())
        .await
        .err()
        .expect("no runtime recorded");
    assert!(off.contains("gents runtime server"), "{off}");
    let shell = open_shell_with(Err(off.clone()), Launch::default());
    let lost = format!("no runtime: check `gents status`, then reopen the shell ({off})");
    assert_eq!(
        shell.next().await,
        Update::Connection(Connection::Lost(lost))
    );
}

/// A switch ends the run only once what was asked before it is answered.
#[nuclei::test]
async fn a_switch_answers_what_was_asked_before_it_ends() {
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let menu = armed.clone();
    // Only the menu's read: the node's snapshot reads skills at startup too.
    let skills = move |query: &str| {
        let asked = without_whitespace(query);
        let read = asked.contains("{Skill(") || asked.contains(":Skill(");
        let read = read && menu.load(std::sync::atomic::Ordering::SeqCst);
        read.then(|| json!({ "data": { answer_root(query, "Skill"): [] } }))
    };
    let fake = FakeGraphql::start(ChatNode::new().await, skills).await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    armed.store(true, std::sync::atomic::Ordering::SeqCst);
    fake.hold(true);
    shell.intend(Intent::ReadMenu(MenuId::Skills));
    fake.posted("Skill(", 1).await;
    let local = gents_shell::source::NodeRef {
        did: "did:key:studio".to_string(),
        name: "studio".to_string(),
        local: true,
    };
    shell.intend(Intent::Act {
        menu: MenuId::Nodes,
        act: MenuAct::Node(gents_shell::source::NodeAct::Use {
            node: local.clone(),
            confirmed: true,
        }),
    });
    assert_eq!(shell.quiet().await, None);
    assert!(!shell.source.is_finished(), "the read is still out");

    fake.hold(false);
    let update = shell.next().await;
    assert!(
        matches!(
            update,
            Update::Menu {
                menu: MenuId::Skills,
                ..
            }
        ),
        "{update:?}"
    );
    assert_eq!(within(shell.source).await, Some(local));
}

/// A running plugin job's row in session `session`, as `list_jobs` reads it.
fn job_row(session: &str, call: &str) -> Value {
    json!({
        "_docID": format!("bae-{call}"),
        "session_id": session,
        "tool_call_id": call,
        "request_id": "r1",
        "request_doc_id": "bae-r1",
        "node_did": "did:key:z6MkNode",
        "filed_under": { "node_did": "did:key:z6MkNode", "session_id": session },
        "requester_did": null,
        "lifecycle_state": "running",
        "started_at": "2026-11-05T12:00:00Z",
        "completed_at": null,
        "job_pin": {
            "script_id": "change_unit",
            "source_digest": "s1",
            "origin": "installed",
            "engine_digest": "e1",
            "plugin_ref": "gents/change-unit",
            "agent_budget": 4,
            "handle": "change-unit-7",
            "cwd": "/srv",
            "adopted_at": 0,
            "args_digest": "a1",
            "chain_root_doc_id": format!("bae-{call}"),
            "ceiling_at_pin": {
                "targets": [],
                "max_live": 1,
                "max_spawns": 1,
                "max_messages_per_slot": 1,
                "result_bytes": 1024,
                "max_wall_secs": 60,
            },
        },
        "job_progress": {
            "title": "cli ux",
            "state": "running",
            "phases": [
                { "title": "build", "state": "active" },
                { "title": "test", "state": "pending" },
            ],
            "active": [],
            "spawned": 0,
            "budget": { "total": 4, "spent": 0, "remaining": 4 },
            "last_event": "",
            "observed_terminal_children": 0,
        },
    })
}

/// A job row of `session` that ended in the tool-call `state`.
fn ended_row(session: &str, call: &str, state: &str) -> Value {
    let mut row = job_row(session, call);
    row["lifecycle_state"] = json!(state);
    row
}

fn background_row(tool: &str, state: &str) -> Value {
    json!({
        "request_id": "r1",
        "tool_call_id": format!("{tool}-call"),
        "tool_name": tool,
        "status": null,
        "lifecycle_state": state,
        "await_mode": "background",
        "started_at": null,
        "node_did": "did:key:z6MkNode",
        "session_id": "s1",
        "filed_under": { "node_did": "did:key:z6MkNode", "session_id": "s1" },
    })
}

/// A posted query as the scripts match it: a typed query sends its values as
/// variables, so they are written back in as literals.
fn posted_query(posted: &Value) -> String {
    let mut query = posted["query"].as_str().unwrap_or_default().to_string();
    if let Some(variables) = posted["variables"].as_object() {
        let mut names: Vec<_> = variables.keys().collect();
        names.sort_by_key(|name| std::cmp::Reverse(name.len()));
        for name in names {
            query = query.replace(&format!("${name}"), &variables[name].to_string());
        }
    }
    query
}

fn without_whitespace(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_whitespace()).collect()
}

/// The filter that opens `list_jobs`' row read.
const JOB_LIST: &str = "AgentToolCall(filter: { has_job_pin: { _eq: true }";

fn is_job_list(query: &str) -> bool {
    without_whitespace(query).contains(&without_whitespace(JOB_LIST))
}

/// The background owner's read of the running calls.
fn is_call_list(query: &str) -> bool {
    query.contains("await_mode") && query.contains(RUNNING_CALLS)
}

/// The key a node answers `query`'s read of `collection` under: its alias, as a view read
/// names one, else the collection.
fn answer_root(query: &str, collection: &str) -> String {
    let before = query.split(&format!("{collection}(")).next().unwrap_or("");
    let alias = before.trim_end().strip_suffix(':').map(|named| {
        let mut name = named.rsplit(|ch: char| !ch.is_alphanumeric() && ch != '_');
        name.next().unwrap_or("").to_string()
    });
    alias.unwrap_or_else(|| collection.to_string())
}

/// Answers `list_jobs`' query with the `jobs` of the session it names, as the node filters
/// them, and the background owner's with `calls`. The node answers the rest.
fn work_answer(query: &str, jobs: &[Value], calls: &[Value]) -> Option<Value> {
    if is_job_list(query) {
        let asked = without_whitespace(query);
        let named = |job: &&Value| {
            asked.contains(&without_whitespace(&format!(
                r#"session_id: {{ _eq: {} }}"#,
                job["session_id"]
            )))
        };
        let jobs: Vec<_> = jobs.iter().filter(named).collect();
        let root = answer_root(query, "AgentToolCall");
        Some(json!({ "data": { root: jobs } }))
    } else if is_call_list(query) {
        Some(json!({ "data": { "AgentToolCall": calls } }))
    } else {
        None
    }
}

/// The work views' reads: the job rows and the running calls.
fn work_reads(fake: &FakeGraphql) -> usize {
    let queries = fake.queries();
    let reads = queries
        .iter()
        .filter(|query| is_job_list(query) || is_call_list(query));
    reads.count()
}

fn shown_job(session: &str, call: &str) -> Job {
    Job {
        address: format!("{session}:{call}"),
        session: session.to_string(),
        name: "change-unit".to_string(),
        title: "cli ux".to_string(),
        status: "build · step 1 of 2".to_string(),
        waiting: false,
        ended: None,
        detail: vec!["● build".to_string(), "○ test".to_string()],
    }
}

fn shown_ended(session: &str, call: &str, status: &str, end: JobEnd) -> Job {
    Job {
        status: status.to_string(),
        ended: Some(end),
        ..shown_job(session, call)
    }
}

fn job_running(session: &str, call: &str) -> Running {
    Running {
        name: "change-unit".to_string(),
        job: "cli ux".to_string(),
        status: "build · step 1 of 2".to_string(),
        state: RunState::Working,
        opens: Opens::Workflow(format!("{session}:{call}")),
    }
}

const RUNNING_CALLS: &str = r#"lifecycle_state: { _in: ["pending", "running"] }"#;

/// The next `count` updates.
async fn take(shell: &Shell, count: usize) -> Vec<Update> {
    let mut read = Vec::with_capacity(count);
    for _ in 0..count {
        read.push(shell.next().await);
    }
    read
}

/// Whether `read` is exactly one work reread: the jobs, the background calls, then `open`
/// sessions' running rows.
fn is_reread(read: &[Update], open: usize) -> bool {
    let [Update::Jobs { .. }, Update::Background { .. }, rows @ ..] = read else {
        return false;
    };
    rows.len() == open
        && rows
            .iter()
            .all(|update| matches!(update, Update::Running { .. }))
}

/// Reads exactly what opening `session` tells before it returns: its transcript, then its
/// running rows.
async fn opening(shell: &Shell, session: &str) -> Vec<Update> {
    let read = take(shell, 2).await;
    let opened = matches!(
        &read[..],
        [Update::Opened { session: shown, .. }, Update::Running { session: listed, .. }]
            if shown == session && listed == session
    );
    assert!(opened, "not only opening {session}: {read:?}");
    read
}

/// Reads exactly the reread a session opening asks for, with `open` sessions open.
async fn reread(shell: &Shell, open: usize) -> Vec<Update> {
    let read = take(shell, open + 2).await;
    assert!(is_reread(&read, open), "not only the reread: {read:?}");
    read
}

/// Reads exactly the two rereads a first send wakes, each told whole in the order its read
/// lands: the work reread for its one open session, and the chat reread that lists the session
/// and its (empty) subagent rows.
async fn first_send_rereads(shell: &Shell, session: &str) -> Vec<Update> {
    let read = take(shell, 5).await;
    let listed = |chat: &[Update]| {
        matches!(
            chat,
            [Update::Sessions(sessions), Update::Running { session: shown, rows }]
                if sessions.iter().any(|listed| listed.id == session)
                    && shown == session
                    && rows.is_empty()
        )
    };
    let work_first = is_reread(&read[..3], 1) && listed(&read[3..]);
    let chat_first = listed(&read[..2]) && is_reread(&read[2..], 1);
    assert!(
        work_first || chat_first,
        "not only the two rereads: {read:?}"
    );
    read
}

/// The `list_jobs` row reads.
fn job_reads(fake: &FakeGraphql) -> Vec<String> {
    let queries = fake.queries().into_iter();
    queries.filter(|query| is_job_list(query)).collect()
}

#[nuclei::test]
async fn jobs_are_read_per_open_session_in_every_state() {
    let fake = FakeGraphql::start(ChatNode::new().await, |query| {
        let jobs = [
            job_row("s1", "call-1"),
            ended_row("s1", "call-2", "completed"),
            job_row("s2", "call-3"),
            ended_row("s1", "call-4", "failed"),
            ended_row("s1", "call-5", "cancelled"),
            ended_row("s1", "call-6", "timedOut"),
        ];
        work_answer(query, &jobs, &[])
    })
    .await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    assert_eq!(job_reads(&fake), Vec::<String>::new(), "no session is open");

    open(&shell, "s1");
    opening(&shell, "s1").await;

    let read = reread(&shell, 1).await;
    let jobs = vec![
        shown_job("s1", "call-1"),
        shown_ended("s1", "call-2", "finished", JobEnd::Done),
        shown_ended("s1", "call-4", "failed", JobEnd::Failed),
        shown_ended("s1", "call-5", "cancelled", JobEnd::Failed),
        shown_ended("s1", "call-6", "timed out", JobEnd::Failed),
    ];
    let listed = Update::Jobs {
        jobs,
        as_of: "live".to_string(),
    };
    assert_eq!(read[0], listed);

    shell.intend(Intent::Open {
        session: "s2".to_string(),
        agent: "a".to_string(),
    });
    opening(&shell, "s2").await;

    let read = reread(&shell, 2).await;
    let mut listed: Vec<_> = read
        .iter()
        .filter_map(|update| match update {
            Update::Jobs { jobs, .. } => Some(jobs),
            _ => None,
        })
        .flatten()
        .map(|job| job.address.as_str())
        .collect();
    listed.sort();
    let all = [
        "s1:call-1",
        "s1:call-2",
        "s1:call-4",
        "s1:call-5",
        "s1:call-6",
        "s2:call-3",
    ];
    assert_eq!(listed, all);
}

#[nuclei::test]
async fn a_tool_call_change_rereads_the_jobs() {
    let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let job = started.clone();
    let fake = FakeGraphql::start(ChatNode::new().await, move |query| {
        let jobs = match job.load(std::sync::atomic::Ordering::SeqCst) {
            true => vec![job_row("s1", "call-1")],
            false => Vec::new(),
        };
        work_answer(query, &jobs, &[])
    })
    .await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    open(&shell, "s1");
    opening(&shell, "s1").await;
    reread(&shell, 1).await;

    started.store(true, std::sync::atomic::Ordering::SeqCst);
    fake.changed();

    let jobs = Update::Jobs {
        jobs: vec![shown_job("s1", "call-1")],
        as_of: "live".to_string(),
    };
    assert_eq!(shell.next().await, jobs);
    let update = shell.next().await;
    assert!(matches!(update, Update::Background { .. }), "{update:?}");
}

/// A request changing, as a turn starting or ending does.
fn turn_changed(fake: &FakeGraphql) {
    fake.chat_changed("AgentRequest");
}

/// The node sends no keep-alives and replays nothing, so an ended subscription is only noticed,
/// and the next turn subscribes again and rereads, once.
#[nuclei::test]
async fn an_ended_subscription_goes_stale_until_the_next_turn() {
    let fake = FakeGraphql::start(ChatNode::new().await, |_| None).await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    let read = work_reads(&fake);

    turn_changed(&fake);
    assert_eq!(shell.quiet().await, None, "a live view needs no reread");
    assert_eq!(work_reads(&fake), read);

    fake.end_streams(|query| query == source::WATCHED);
    for _ in 0..2 {
        let update = shell.next().await;
        let (Update::Jobs { as_of, .. } | Update::Background { as_of, .. }) = &update else {
            panic!("{update:?}");
        };
        assert!(as_of.starts_with("as of "), "{update:?}");
    }
    assert_eq!(work_reads(&fake), read, "ending reads nothing");

    turn_changed(&fake);
    let live = |update: &Update| matches!(update, Update::Jobs { as_of, .. } | Update::Background { as_of, .. } if as_of == "live");
    assert!(live(&shell.next().await));
    assert!(live(&shell.next().await));
    assert_eq!(fake.subscribed(source::WATCHED), 2);
    let queries = fake.queries();
    let again = queries.iter().rposition(|query| query == source::WATCHED);
    let reread = queries.iter().rposition(|query| is_call_list(query));
    assert!(again < reread, "it subscribes before it reads: {queries:?}");

    turn_changed(&fake);
    assert_eq!(shell.quiet().await, None, "live again");
    assert_eq!(work_reads(&fake), read + 1);
}

#[nuclei::test]
async fn a_sessions_jobs_follow_its_subagents_in_its_running_rows() {
    let node = ChatNode::new().await;
    spawned(&node, &[("c1", "completed")]).await;
    let fake = FakeGraphql::start(node, |query| {
        let jobs = [
            job_row("s1", "call-1"),
            ended_row("s1", "call-3", "completed"),
            job_row("s2", "call-2"),
        ];
        work_answer(query, &jobs, &[])
    })
    .await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    open(&shell, "s1");

    let opened = shell.next().await;
    assert!(matches!(opened, Update::Opened { .. }), "{opened:?}");
    let subagent = row("c1", "done", RunState::Done);
    assert_eq!(shell.next().await, rows("s1", vec![subagent.clone()]));
    let read = reread(&shell, 1).await;
    let expected = vec![subagent, job_running("s1", "call-1")];
    assert_eq!(
        read.last(),
        Some(&rows("s1", expected.clone())),
        "a finished run is not running"
    );

    fake.changed();
    let update = shell.next().await;
    assert!(matches!(update, Update::Jobs { .. }), "{update:?}");
    let update = shell.next().await;
    assert!(matches!(update, Update::Background { .. }), "{update:?}");
    assert_eq!(shell.next().await, rows("s1", expected));
}

#[nuclei::test]
async fn a_failed_job_read_is_one_notice_and_the_background_still_reads() {
    let fake = FakeGraphql::start(ChatNode::new().await, |query| match is_job_list(query) {
        true => Some(json!({ "data": null, "errors": [{ "message": "the job store is closed" }] })),
        false => work_answer(query, &[], &[background_row("bash", "running")]),
    })
    .await;
    let shell = open_shell(fake.work());
    shell.ready().await;

    open(&shell, "s1");
    opening(&shell, "s1").await;

    let update = shell.next().await;
    let Update::Notice(notice) = &update else {
        panic!("{update:?}");
    };
    assert!(
        notice.starts_with("jobs: job store unavailable: "),
        "{notice}"
    );
    assert!(notice.contains("the job store is closed"), "{notice}");
    let read = reread(&shell, 1).await;
    let [Update::Jobs { jobs, as_of }, Update::Background { calls, .. }, _] = &read[..] else {
        unreachable!()
    };
    assert!(jobs.is_empty(), "{jobs:?}");
    assert!(as_of.starts_with("as of "), "not live: {as_of}");
    assert_eq!(calls[0].name, "bash", "one notice, then the calls");
}

#[nuclei::test]
async fn a_failed_reread_after_a_good_one_says_as_of() {
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fails = failing.clone();
    let fake = FakeGraphql::start(ChatNode::new().await, move |query| {
        let failed = fails.load(std::sync::atomic::Ordering::SeqCst);
        match failed && is_job_list(query) {
            true => {
                Some(json!({ "data": null, "errors": [{ "message": "the job store is closed" }] }))
            }
            false => work_answer(query, &[job_row("s1", "call-1")], &[]),
        }
    })
    .await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    open(&shell, "s1");
    opening(&shell, "s1").await;
    reread(&shell, 1).await;

    failing.store(true, std::sync::atomic::Ordering::SeqCst);
    fake.changed();

    let update = shell.next().await;
    assert!(matches!(update, Update::Notice(_)), "{update:?}");
    let update = shell.next().await;
    let Update::Jobs { jobs, as_of } = &update else {
        panic!("{update:?}");
    };
    assert_eq!(jobs, &[shown_job("s1", "call-1")], "the last good rows");
    assert!(as_of.starts_with("as of "), "not live: {as_of}");
    let update = shell.next().await;
    assert!(
        matches!(&update, Update::Background { as_of, .. } if as_of == "live"),
        "{update:?}"
    );
}

/// A reread waits on the node, never the chat: transcripts and intents go on meanwhile.
#[nuclei::test]
async fn a_slow_reread_holds_back_no_chat() {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let request = node.request("s1", "t1", "processing").await;
    let fake = FakeGraphql::start(node, |query| work_answer(query, &[], &[])).await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    open(&shell, "s1");
    shell.until(|update| is_rows_of(update, "s1")).await;
    reread(&shell, 1).await;
    let jobs = job_reads(&fake).len();
    fake.hold(true);
    fake.changed();
    fake.posted(JOB_LIST, jobs + 1).await;

    fake.node
        .text(&request, 0, MessageRole::Assistant, "Hel")
        .await;
    fake.chat_changed("AgentMessage");
    let update = shell.next().await;
    assert!(matches!(update, Update::Item { .. }), "{update:?}");
    shell.intend(send(0, Some("s2"), &did("a"), "hi"));
    let update = shell.next().await;
    assert!(matches!(update, Update::Turn { .. }), "{update:?}");

    fake.hold(false);
    let update = shell.next().await;
    assert!(matches!(update, Update::Jobs { .. }), "{update:?}");
    let update = shell.next().await;
    assert!(matches!(update, Update::Background { .. }), "{update:?}");
}

fn is_menu(update: &Update) -> bool {
    matches!(update, Update::Menu { .. })
}

/// The installed workflows are read from the home alone.
#[nuclei::test]
async fn a_menu_without_work_says_why() {
    let off: Result<Work, String> = Err("no runtime recorded".to_string());
    let home = tempfile::tempdir().unwrap();

    let tasks = super::menus::read_menu(&off, home.path(), OWNER, MenuId::Tasks).await;
    let installed = super::menus::read_menu(&off, home.path(), OWNER, MenuId::Workflows).await;

    assert_eq!(tasks, Err("no runtime recorded".to_string()));
    assert_eq!(installed, Ok(Vec::new()));
}

/// The served node's agent `engineer`, writing as the runtime writes for it.
fn engineer(node: &Arc<defra_node::Node>) -> ConfigAccess {
    let root = gents_session::test_support::lineage_fixtures::fixture_signer();
    let binding = gents_host::test_support::fixture_agent_named("engineer");
    let agent = gents_store::identity::resolve_agent_identity(&root, &binding).unwrap();
    let actor = ::identity::Did::new(agent.did()).unwrap();
    ConfigAccess::local_managed_agent(node.clone(), actor, agent.as_ref()).unwrap()
}

/// Context accounting of `used` input tokens in a 200k window that compacts at 150k.
fn accounting(used: usize) -> String {
    use gents_protocol::rendered_request::{
        ContextAccounting, ContextCompactionReason, ContextInputComponents,
        CONTEXT_ACCOUNTING_VERSION,
    };
    serde_json::to_string(&ContextAccounting {
        accounting_version: CONTEXT_ACCOUNTING_VERSION,
        history_stubbing: Default::default(),
        turn_index: 0,
        attempt: 0,
        estimator: "test".to_string(),
        components: ContextInputComponents {
            messages: used,
            documents: 0,
            tool_schemas: 0,
            additional_parameters: 0,
            output_schema: 0,
        },
        estimated_input_tokens: used,
        raw_estimated_input_tokens: None,
        input_calibration_basis_points: None,
        anchored_input_tokens: None,
        context_window: 200_000,
        compaction_threshold_basis_points: 7_500,
        compaction_threshold_tokens: 150_000,
        configured_max_output_tokens: None,
        effective_max_output_tokens: None,
        compaction_reason: ContextCompactionReason::BelowThreshold,
        pre_compaction_input_tokens: None,
    })
    .unwrap()
}

#[nuclei::test]
async fn an_agents_inference_call_reads_as_the_clis_user() {
    let (node, work, _home) = served_settings().await;
    let user = work.access().actor_did().unwrap();
    let agent = engineer(&node);
    let runtime = ConfigAccess::local_as(node.clone(), ::identity::Did::new(OWNER).unwrap());
    let agent_did = agent.actor_did().unwrap();
    let baseline = gents_store::identity::GrantSet::AgentBaseline;
    let grantee = ::identity::Did::new(&agent_did).unwrap();
    baseline.grant(&runtime, &grantee).await.unwrap();
    let session =
        gents_session::test_support::create_agent_owned_session(&agent, OWNER, "s1", Some(&user))
            .await;
    let request = json!({
        "request_id": "r1", "purpose": "normal", "node_did": OWNER, "requester_did": user,
        "agent_did": agent_did, "session_id": "s1", "content": "work",
        "lifecycle_state": "completed", "interrupt_generation": 0,
        "created_at": "2026-11-05T12:00:00Z",
    });
    // The User's endpoint refuses ordinary creates; an ordinary create by the same signer stands
    // in for admission's signed one, as `seeding_access` writes.
    let signing = work.endpoint.held_client_signing_capability().unwrap();
    let endpoint = GraphqlEndpoint::as_principal(work.endpoint.url(), &user);
    let as_user = ConfigAccess::Graphql(
        endpoint
            .with_client_signing_capability(signing.clone())
            .unwrap(),
    );
    let created = as_user
        .transact_write("test.user_agent_request", |txn| {
            let request = &request;
            Box::pin(async move {
                txn.execute_with_variables(
                    "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                    &json!({ "input": gents_store::test_support::filed_input_in_txn(txn, "AgentRequest", serde_json::json!(request)).await}),
                )
                .await
            })
        })
        .await
        .unwrap();
    let doc = gents_protocol::graphql::extract_mutation_doc_id(&created, "AgentRequest").unwrap();
    let written = agent.transact_write("test.agent_inference_call", |txn| {
        let (doc, session, agent_did) = (&doc, &session, &agent_did);
        Box::pin(async move {
            let call = json!({
                "call_id": "c1", "request_id": "r1", "request_doc_id": doc, "call_seq": 1,
                "session_id": "s1", "node_did": OWNER, "agent_did": agent_did,
                "call_kind": "inference", "queued_at": "2026-11-05T12:00:01Z",
                "context_accounting_json": accounting(84_312),
            });
            let created = txn
                .execute_with_variables(
                    "mutation($input: InferenceCallMutationInputArg!) { create_InferenceCall(input: $input) { _docID } }",
                    &gents_store::test_support::filed_under(&call, session),
                )
                .await?;
            let call = gents_protocol::graphql::extract_mutation_doc_id(&created, "InferenceCall")?;
            txn.add_resource_relationship("InferenceCall", &call, "parent", "sessions", session)
                .await?;
            Ok::<_, anyhow::Error>(())
        })
    });
    written.await.unwrap();

    let loaded = gents_observe::client_inference::load_latest_session_request_context(
        &work.access(),
        OWNER,
        Some(&user),
        "s1",
    )
    .await;

    let loaded = loaded
        .unwrap()
        .expect("the User reads the Agent's accounted call");
    assert_eq!(loaded.accounting.estimated_input_tokens, 84_312);
}

/// The shell on `node`, served as `served` serves one, once its runtime says its agent
/// `engineer` is ready.
async fn shell_on_served(node: &Arc<defra_node::Node>, work: Work) -> Shell {
    let runtime = ConfigAccess::local_as(node.clone(), ::identity::Did::new(OWNER).unwrap());
    publish_ready(&runtime, &["engineer"]).await;
    let shell = open_shell(work);
    shell.opened_as(&[&did("engineer")]).await;
    let update = shell.next().await;
    assert!(matches!(update, Update::Jobs { .. }), "{update:?}");
    let update = shell.next().await;
    assert!(matches!(update, Update::Background { .. }), "{update:?}");
    shell
}

#[nuclei::test]
async fn an_act_notices_and_rereads_its_menu() {
    let (node, work, _home) = served_settings().await;
    let shell = shell_on_served(&node, work).await;

    shell.intend(Intent::Act {
        menu: MenuId::Skills,
        act: MenuAct::SetEnabled {
            doc: Doc::Skill,
            id: "review".into(),
            label: "Review".into(),
            enabled: false,
        },
    });

    let told = shell.until(is_menu).await;
    let [Update::Notice(notice), Update::Menu {
        menu: MenuId::Skills,
        rows: Ok(rows),
    }] = &told[..]
    else {
        panic!("{told:?}");
    };
    assert_eq!(notice, "Review is off");
    let texts: Vec<_> = rows.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            " + New skill",
            " ● lint   0 tools",
            " ○ Review   2 tools · disabled"
        ]
    );
    shell.close().await;
    node.shutdown().await.expect("node shutdown");
}

fn read_tree() -> Intent {
    Intent::WorkingTree { agent: did("a") }
}

fn is_tree(update: &Update) -> bool {
    matches!(update, Update::WorkingTree(_))
}

fn on_tree(node: &ChatNode, tree: &std::path::Path) -> Shell {
    let launch = Launch {
        tree: Some(tree.into()),
        ..Default::default()
    };
    open_shell_with(Ok(node.work()), launch)
}

#[nuclei::test]
async fn the_working_tree_is_read_from_git_in_the_tool_root() {
    let repo = repository();
    std::fs::write(repo.path().join("a.rs"), "a\n").unwrap();
    git(repo.path(), &["add", "a.rs"]);
    git(repo.path(), &["commit", "-m", "a"]);
    std::fs::write(repo.path().join("a.rs"), "b\n").unwrap();
    let node = ChatNode::new().await;
    let shell = on_tree(&node, repo.path());
    shell.ready_on_trunk().await;

    shell.intend(read_tree());

    let read = shell.until(is_tree).await;
    let edited = Change::new(
        String::new(),
        "a.rs".to_string(),
        ChangeKind::Update,
        "@@ -1 +1 @@\n-a\n+b\n".to_string(),
    );
    assert_eq!(read.last(), Some(&Update::WorkingTree(Ok(vec![edited]))));
}

#[nuclei::test]
async fn a_refused_working_tree_read_says_why() {
    let plain = tempfile::tempdir().unwrap();
    let node = ChatNode::new().await;
    let shell = on_tree(&node, plain.path());
    shell.ready().await;

    shell.intend(read_tree());
    let read = shell.until(is_tree).await;
    let Some(Update::WorkingTree(Err(why))) = read.last() else {
        panic!("{read:?}");
    };
    assert!(
        why.starts_with("git rev-parse --show-toplevel failed: "),
        "{why}"
    );

    let shell = open_shell(node.work());
    shell.ready().await;
    shell.intend(read_tree());
    let read = shell.until(is_tree).await;
    let unread = Update::WorkingTree(Err("no working directory to read".to_string()));
    assert_eq!(read.last(), Some(&unread));
}

/// A repository whose git, once `hold` includes a named pipe in its config, waits on it
/// until `release` lets it go: git blocks opening the pipe until a writer opens it.
#[cfg(unix)]
struct Held {
    repo: tempfile::TempDir,
    /// Outside the repository, which would list it as an untracked file and read it.
    _pipes: tempfile::TempDir,
    pipe: std::path::PathBuf,
    config: String,
}

#[cfg(unix)]
impl Held {
    fn new() -> Held {
        let repo = repository();
        let pipes = tempfile::tempdir().unwrap();
        let pipe = pipes.path().join("held");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let config = std::fs::read_to_string(repo.path().join(".git/config")).unwrap();
        Held {
            repo,
            _pipes: pipes,
            pipe,
            config,
        }
    }

    fn hold(&self) {
        let held = format!(
            "{}[include]\n\tpath = {}\n",
            self.config,
            self.pipe.display()
        );
        std::fs::write(self.repo.path().join(".git/config"), held).unwrap();
    }

    /// Waits until git has opened the pipe, restores the config so no later git waits, then
    /// ends the pipe empty, so the waiting git reads on.
    async fn release(&self) {
        let (pipe, repo) = (self.pipe.clone(), self.repo.path().to_path_buf());
        let config = self.config.clone();
        let released = nuclei::task::spawn_blocking(move || {
            let writer = std::fs::OpenOptions::new().write(true).open(&pipe).unwrap();
            std::fs::write(repo.join(".git/config"), config).unwrap();
            drop(writer);
        });
        within(released).await;
    }
}

/// A read waits on git, never the chat: another intent is answered meanwhile.
#[cfg(unix)]
#[nuclei::test]
async fn a_working_tree_read_holds_up_no_other_intent() {
    let held = Held::new();
    let node = ChatNode::new().await;
    let shell = on_tree(&node, held.repo.path());
    shell.ready_on_trunk().await;
    held.hold();

    shell.intend(read_tree());
    shell.intend(Intent::Refresh);

    let update = shell.next().await;
    assert!(matches!(update, Update::Jobs { .. }), "{update:?}");
    held.release().await;
    shell.until(is_tree).await;
}

/// The next two asked for while the first is out become one read, so the older answer never
/// lands after the newer one.
#[cfg(unix)]
#[nuclei::test]
async fn working_tree_reads_land_in_order() {
    let held = Held::new();
    let node = ChatNode::new().await;
    let shell = on_tree(&node, held.repo.path());
    shell.ready_on_trunk().await;
    held.hold();

    for _ in 0..3 {
        shell.intend(read_tree());
    }
    shell.intend(Intent::Refresh);
    let update = shell.next().await;
    assert!(matches!(update, Update::Jobs { .. }), "{update:?}");
    let update = shell.next().await;
    assert!(matches!(update, Update::Background { .. }), "{update:?}");
    held.release().await;

    let first = shell.until(is_tree).await;
    assert_eq!(first.last(), Some(&Update::WorkingTree(Ok(Vec::new()))));
    let second = shell.until(is_tree).await;
    assert_eq!(second.last(), Some(&Update::WorkingTree(Ok(Vec::new()))));
    assert_eq!(
        shell.quiet().await,
        None,
        "the two asked meanwhile are read once"
    );
}
fn node_settings() -> Value {
    node_settings_of(OWNER)
}

fn node_settings_of(did: &str) -> Value {
    json!({
        "node": { "node_did": did },
        "default_agent_selection": { "node_did": did, "default_agent_did": "engineer" },
        "inference_backends": [{
            "node_did": did,
            "backend_id": "backend",
            "name": "Backend",
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:1/v1",
            "auth": { "kind": "unauthenticated" },
        }],
        "inference_profiles": [{
            "node_did": did,
            "profile_id": "profile",
            "backend_id": "backend",
            "model_name": "model",
        }],
        "agents": [{
            "node_did": did,
            "agent_did": "engineer",
            "display_name": "Engineer",
            "inference_profile_id": "profile",
        }],
        "tasks": [{
            "node_did": did,
            "task_id": "triage",
            "display_name": "Triage",
            "agent_did": "engineer",
            "prompt_template": "triage the inbox",
        }],
        "schedules": [{
            "node_did": did,
            "schedule_id": "daily",
            "display_name": "Daily",
            "cadence": { "kind": "cron", "expression": "0 2 * * *", "timezone": "UTC" },
        }],
        "triggers": [{
            "node_did": did,
            "trigger_id": "nightly",
            "display_name": "Nightly",
            "task_id": "triage",
            "source": { "kind": "schedule", "schedule_id": "daily" },
        }],
        "skills": [{
            "node_did": did,
            "skill_id": "review",
            "name": "review",
            "display_name": "Review",
            "tool_refs": ["read", "grep"],
        }, {
            "node_did": did,
            "skill_id": "lint",
        }],
    })
}

/// A node served with `node_settings`, and the shell's work on it.
async fn served_settings() -> (Arc<defra_node::Node>, Work, tempfile::TempDir) {
    served(node_settings()).await
}

/// A node served with `config`, and the shell's work on it as the User who owns it.
async fn served(config: Value) -> (Arc<defra_node::Node>, Work, tempfile::TempDir) {
    let served = gents_host::test_support::served_config(config).await;
    let home = tempfile::tempdir().unwrap();
    let work = Work {
        endpoint: served.user.clone(),
        home: home.path().into(),
    };
    (served.node.clone(), work, home)
}

async fn menu_texts(work: &Work, menu: MenuId) -> Vec<String> {
    let rows = super::menus::read_menu(&Ok(work.clone()), &work.home, OWNER, menu).await;
    rows.unwrap().into_iter().map(|row| row.text).collect()
}

#[nuclei::test]
async fn a_skill_turns_off_on_a_served_node() {
    let (node, work, home) = served_settings().await;
    let off = MenuAct::SetEnabled {
        doc: Doc::Skill,
        id: "review".to_string(),
        label: "Review".to_string(),
        enabled: false,
    };

    let turned = super::menus::act(&work, home.path(), OWNER, &off).await;

    assert_eq!(turned, Ok("Review is off".to_string()));
    assert_eq!(
        menu_texts(&work, MenuId::Skills).await,
        [
            " + New skill",
            " ● lint   0 tools",
            " ○ Review   2 tools · disabled"
        ]
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_skill_copy_is_renamed_as_the_desktop_does() {
    let (node, work, home) = served_settings().await;
    let duplicate = |id: &str| MenuAct::Duplicate(Doc::Skill, id.to_string());

    let named = super::menus::act(&work, home.path(), OWNER, &duplicate("review")).await;
    let bare = super::menus::act(&work, home.path(), OWNER, &duplicate("lint")).await;

    assert_eq!(named, Ok("Duplicated Review".to_string()));
    assert_eq!(bare, Ok("Duplicated lint".to_string()));
    let skills = query_collection_sorted(&work.access(), SKILL_SPEC, OWNER).await;
    let mut copies: Vec<_> = skills
        .unwrap()
        .into_iter()
        .filter(|skill| skill["skill_id"].as_str().unwrap().starts_with("skill-"))
        .map(|skill| {
            let shown = |field: &str| skill[field].clone();
            (shown("name"), shown("display_name"), shown("tool_refs"))
        })
        .collect();
    copies.sort_by_key(|(name, ..)| name.to_string());
    assert_eq!(
        copies,
        [
            (json!("lint-copy"), json!("lint copy"), Value::Null),
            (
                json!("review-copy"),
                json!("Review copy"),
                json!(["read", "grep"])
            ),
        ]
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_duplicate_is_a_new_document_off() {
    let (node, work, home) = served_settings().await;
    let duplicate = MenuAct::Duplicate(Doc::Trigger, "nightly".to_string());

    let duplicated = super::menus::act(&work, home.path(), OWNER, &duplicate).await;

    assert_eq!(duplicated, Ok("Duplicated Nightly".to_string()));
    let work = Ok(work);
    let rows = super::menus::read_menu(&work, home.path(), OWNER, MenuId::Triggers).await;
    let rows = rows.unwrap();
    let texts: Vec<_> = rows.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            " + New trigger",
            " ● Nightly   Every day at 02:00 · run Triage with Engineer",
            " ○ Nightly copy   Every day at 02:00 · run Triage with Engineer",
        ]
    );
    let Some(MenuAct::Open(FormRef::Edit(Doc::Trigger, copy))) = &rows[2].enter else {
        panic!("{:?}", rows[2]);
    };
    assert!(copy.starts_with("trig-"), "{copy}");
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_trigger_reads_its_own_nodes_schedule() {
    let (node, work, _home) = served_settings().await;
    let keys = tempfile::tempdir().unwrap();
    let other =
        gents_store::identity::KeyIdentity::load_or_create(keys.path().join("other.key"), None)
            .unwrap();
    let other = gents_store::identity::NodeIdentity::did(&other).to_string();
    let theirs = json!({
        "node": { "node_did": other },
        "schedules": [{
            "node_did": other,
            "schedule_id": "daily",
            "cadence": { "kind": "interval", "interval_secs": 60 },
        }],
    });
    let plan = gents_documents::DesiredStateApplyPlan::from_node_export_config(
        &serde_json::from_value(theirs).unwrap(),
    )
    .unwrap();
    work.access()
        .transact_write("test.other_node", |txn| {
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
        .unwrap();
    let theirs = query_collection_sorted(&work.access(), SCHEDULE_SPEC, &other).await;
    assert_eq!(theirs.unwrap().len(), 1);

    assert_eq!(
        menu_texts(&work, MenuId::Triggers).await,
        [
            " + New trigger",
            " ● Nightly   Every day at 02:00 · run Triage with Engineer"
        ]
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_schedule_in_use_is_not_deleted() {
    let (node, work, home) = served_settings().await;
    let delete = |doc, id: &str, label: &str| MenuAct::Delete {
        doc,
        id: id.to_string(),
        label: label.to_string(),
    };
    let daily = delete(Doc::Schedule, "daily", "Daily");

    let refused = super::menus::act(&work, home.path(), OWNER, &daily).await;

    let Err(refused) = refused else {
        panic!("{refused:?}");
    };
    assert!(
        refused.starts_with("Couldn’t delete Daily: ") && refused.contains("nightly"),
        "{refused}"
    );
    assert_eq!(
        menu_texts(&work, MenuId::Schedules).await,
        [" + New schedule", " Daily   0 2 * * *"]
    );
    let nightly = delete(Doc::Trigger, "nightly", "Nightly");
    let trigger = super::menus::act(&work, home.path(), OWNER, &nightly).await;
    let schedule = super::menus::act(&work, home.path(), OWNER, &daily).await;
    assert_eq!(trigger, Ok("Deleted Nightly".to_string()));
    assert_eq!(schedule, Ok("Deleted Daily".to_string()));
    assert_eq!(
        menu_texts(&work, MenuId::Schedules).await,
        [
            " + New schedule",
            " No schedules.",
            " A trigger binds a task to a schedule."
        ]
    );
    node.shutdown().await.expect("node shutdown");
}

/// The values the shell sends for `form` as it opened: no heading, fixed or hidden field.
fn as_opened(form: &gents_shell::source::Form) -> Vec<(String, String)> {
    use gents_shell::source::FieldKind;
    let sent = form.fields.iter().filter(|field| {
        let typed = !matches!(field.kind, FieldKind::Heading | FieldKind::Fixed);
        typed && shown(form, field)
    });
    sent.map(|field| (field.key.clone(), field.value.clone()))
        .collect()
}

/// Whether `form` shows `field`: its `when` holds, on a field it shows.
fn shown(form: &gents_shell::source::Form, field: &gents_shell::source::FormField) -> bool {
    field.when.as_ref().is_none_or(|(key, values)| {
        let on = form.fields.iter().find(|on| on.key == *key);
        on.is_some_and(|on| values.contains(&on.value) && shown(form, on))
    })
}

fn with(values: Vec<(String, String)>, key: &str, value: &str) -> Vec<(String, String)> {
    let edit = |(sent, was): (String, String)| match sent == key {
        true => (sent, value.to_string()),
        false => (sent, was),
    };
    values.into_iter().map(edit).collect()
}

#[nuclei::test]
async fn owner_rules_come_back_in_the_status() {
    let (node, work, _home) = served_settings().await;
    let access = work.access();
    let (grouping, cadence) = (FormRef::New(Doc::EventSource), FormRef::New(Doc::Schedule));
    let grouped = super::forms::open(&access, OWNER, &grouping, "evsrc-a").await;
    let grouped = with(
        as_opened(&grouped.unwrap()),
        "correlation_field",
        "session_id",
    );
    let grouped = with(grouped, "expected_count", "2");
    let grouped = with(grouped, "timeout_secs", "60");
    let grouped = with(grouped, "min_count", "3");
    let cron = super::forms::open(&access, OWNER, &cadence, "sched-a").await;
    let cron = with(as_opened(&cron.unwrap()), "expression", "every day");

    let over = super::forms::save(&access, &work.home, OWNER, &grouping, &grouped, "evsrc-a").await;
    let bad = super::forms::save(&access, &work.home, OWNER, &cadence, &cron, "sched-a").await;

    let Err(FormError {
        field: None,
        message: over,
    }) = over
    else {
        panic!("{over:?}");
    };
    assert!(
        over.contains("min_count 3 exceeds expected_count 2"),
        "{over}"
    );
    let owner = gents_documents::schedule_cron::validate_cron_schedule("every day", "UTC", None);
    let owner = format!("{:#}", owner.unwrap_err());
    let Err(FormError {
        field: None,
        message: bad,
    }) = bad
    else {
        panic!("{bad:?}");
    };
    assert!(bad.contains(&owner), "{bad} does not carry {owner}");
    assert_eq!(
        menu_texts(&work, MenuId::EventSources).await,
        [
            " + New event source",
            " No event sources.",
            " A trigger binds a task to a reusable source."
        ]
    );
    assert_eq!(
        menu_texts(&work, MenuId::Schedules).await,
        [" + New schedule", " Daily   0 2 * * *"]
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn an_edit_keeps_what_the_form_does_not_show() {
    let mut config = node_settings();
    config["contexts"] = json!([
        { "node_did": OWNER, "context_id": "main", "skill_ids": ["commit"] },
    ]);
    config["agents"][0]["context_id"] = json!("main");
    config["skills"].as_array_mut().unwrap().push(json!({
        "node_did": OWNER,
        "skill_id": "commit",
        "name": "commit",
        "display_name": "Commit",
        "instructions": "Stage, then commit.",
        "created_at": "2026-01-01T00:00:00Z",
        "tags": ["gents:pack:acme/git", "vcs"],
    }));
    let (node, work, _home) = served(config).await;
    let access = work.access();
    let commit = FormRef::Edit(Doc::Skill, "commit".to_string());

    let form = super::forms::open(&access, OWNER, &commit, "commit").await;
    let form = form.unwrap();
    let values = with(as_opened(&form), "display_name", "Commit changes");
    let values = with(values, "tags", "vcs, daily");
    let saved = super::forms::save(&access, &work.home, OWNER, &commit, &values, "commit").await;

    assert_eq!(form.note, ["Used by Engineer · From acme/git"]);
    assert_eq!(saved, Ok("Saved".to_string()));
    let stored = crate::commands::config::crud::load_one(&access, SKILL_SPEC, OWNER, "commit");
    let stored = stored.await.unwrap();
    assert_eq!(stored["display_name"], json!("Commit changes"));
    assert_eq!(stored["instructions"], json!("Stage, then commit."));
    assert_eq!(
        stored["tags"],
        json!(["gents:pack:acme/git", "vcs", "daily"])
    );
    assert_eq!(stored["created_at"], json!("2026-01-01T00:00:00Z"));
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn new_then_nothing_writes_nothing() {
    let (node, work, _home) = served_settings().await;
    let access = work.access();
    let skills = || query_collection_sorted(&access, SKILL_SPEC, OWNER);
    let before = skills().await.unwrap();

    let new = FormRef::New(Doc::Skill);
    let form = super::forms::open(&access, OWNER, &new, "skill-new").await;

    assert_eq!(form.unwrap().title, "New skill");
    assert_eq!(skills().await.unwrap(), before);
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_new_form_saves_under_the_id_it_showed() {
    let (node, work, _home) = served(node_settings()).await;
    let access = work.access();
    let shell = shell_on_served(&node, work).await;
    let new = FormRef::New(Doc::Skill);

    shell.intend(Intent::OpenForm {
        form: new.clone(),
        opening: 7,
    });
    let opened = shell
        .until(|update| matches!(update, Update::Form { .. }))
        .await;
    let Some(Update::Form {
        opening: 7,
        result: Ok(form),
        ..
    }) = opened.last()
    else {
        panic!("{opened:?}");
    };
    let id = form.fields.iter().find(|field| field.key == "skill_id");
    let id = id.unwrap().value.clone();
    let values = with(as_opened(form), "name", "drafts");
    shell.intend(Intent::SaveForm {
        form: new.clone(),
        opening: 7,
        values: FormValues(values.clone()),
    });
    let saved = shell
        .until(|update| matches!(update, Update::FormSaved { .. }))
        .await;
    let act = gents_shell::source::FormAct::RunSchedule;
    shell.intend(Intent::FormAct {
        form: new.clone(),
        opening: 7,
        act,
        values: FormValues(values),
    });
    let noted = shell
        .until(|update| matches!(update, Update::FormNote { .. }))
        .await;

    let done = Update::FormSaved {
        form: new.clone(),
        opening: 7,
        result: Ok("Saved".to_string()),
    };
    assert_eq!(saved.last(), Some(&done));
    let not_wired = Update::FormNote {
        form: new,
        opening: 7,
        text: "not wired yet".to_string(),
        tone: Tone::Warn,
    };
    assert_eq!(noted.last(), Some(&not_wired));
    assert!(id.starts_with("skill-"), "{id}");
    let skills = query_collection_sorted(&access, SKILL_SPEC, OWNER).await;
    let drafts = skills
        .unwrap()
        .into_iter()
        .find(|skill| skill["skill_id"] == *id);
    let drafts = drafts.expect("the skill saved under the id its form showed");
    assert_eq!(
        (&drafts["name"], &drafts["enabled"]),
        (&json!("drafts"), &json!(false))
    );
    shell.close().await;
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_schedule_runs_now_through_its_trigger() {
    let did = OWNER.to_string();
    let mut config = node_settings_of(&did);
    config["schedules"].as_array_mut().unwrap().push(json!({
        "node_did": did,
        "schedule_id": "weekly",
        "cadence": { "kind": "cron", "expression": "0 9 * * 1", "timezone": "UTC" },
    }));
    let (node, served, _) = served(config).await;
    let (home, _) = home_serving(served.endpoint.url(), None);
    let work = Work {
        home: home.path().into(),
        ..served
    };
    let access = work.access();
    let run = |schedule: &str| FormRef::Edit(Doc::Schedule, schedule.to_string());
    let act = gents_shell::source::FormAct::RunSchedule;

    let started = super::forms::act(
        gents_store::test_support::test_edge(),
        &access,
        &did,
        &run("daily"),
        &act,
        &[],
        "daily",
    )
    .await;
    let refused = super::forms::act(
        gents_store::test_support::test_edge(),
        &access,
        &did,
        &run("weekly"),
        &act,
        &[],
        "weekly",
    )
    .await;

    let (text, tone) = started;
    assert_eq!(tone, Tone::Plain, "{text}");
    let request = text.strip_prefix("Schedule started · ").expect(&text);
    let query = format!(
        r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ caused_by_trigger_kind retry_key }} }}"#,
        gents_store::graphql::escape_graphql_string(request)
    );
    let written = access.execute(&query).await.unwrap();
    let fired = &written["data"]["AgentRequest"][0];
    let task = fired["retry_key"].as_str().unwrap_or_default();
    assert_eq!(fired["caused_by_trigger_kind"], "manual", "{written}");
    assert!(task.contains(":manual:triage:"), "{written}");
    let no_trigger = "Couldn’t run the schedule: schedule weekly has no enabled Trigger\n\
                      Next: gents config trigger list";
    assert_eq!(refused, (no_trigger.to_string(), Tone::Warn));
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_new_trigger_on_a_preset_writes_schedule_task_and_trigger() {
    let (node, work, _home) = served_settings().await;
    let access = work.access();
    let new = FormRef::New(Doc::Trigger);

    let form = super::forms::open(&access, OWNER, &new, "trig-abc").await;
    let form = form.unwrap();
    let sent_with = |pairs: &[(&str, &str)]| {
        let mut form = form.clone();
        for field in &mut form.fields {
            if let Some((_, value)) = pairs.iter().find(|(key, _)| *key == field.key) {
                field.value = value.to_string();
            }
        }
        as_opened(&form)
    };
    let keys = |pairs: &[(&str, &str)]| {
        let sent = sent_with(pairs).into_iter();
        sent.map(|(key, _)| key).collect::<Vec<_>>()
    };
    let prompt = "Summarise the inbox.\nThen post it.";
    let custom = sent_with(&[
        ("preset", "custom"),
        ("cron", "every day"),
        ("prompt", prompt),
    ]);
    let values = sent_with(&[("prompt", prompt)]);
    let save = |values| super::forms::save(&access, &work.home, OWNER, &new, values, "trig-abc");
    let refused = save(&custom).await;
    let saved = save(&values).await;

    assert_eq!(
        keys(&[]),
        ["name", "kind", "schedule", "preset", "task", "prompt", "agent", "enable"]
    );
    assert_eq!(
        keys(&[("preset", "custom")])[..5],
        ["name", "kind", "schedule", "preset", "cron"]
    );
    assert_eq!(
        keys(&[("kind", "event")])[..5],
        ["name", "kind", "event", "collection", "event_kind"]
    );
    let zone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string());
    let owner = gents_documents::schedule_cron::validate_cron_schedule("every day", &zone, None);
    let owner = format!("{:#}", owner.unwrap_err());
    let Err(FormError {
        field: None,
        message: refused,
    }) = refused
    else {
        panic!("{refused:?}");
    };
    assert!(refused.contains(&owner), "{refused} does not carry {owner}");
    assert_eq!(saved, Ok("Saved".to_string()));
    let stored = |spec, id| load_one(&access, spec, OWNER, id);
    let schedule = stored(SCHEDULE_SPEC, "sched-abc").await.unwrap();
    assert_eq!(schedule["display_name"], json!("Every day at 09:00"));
    assert_eq!(
        schedule["cadence"],
        json!({
            "kind": "cron",
            "expression": "0 9 * * *",
            "timezone": zone,
            "missed_run_policy": "latest_only",
        })
    );
    let trigger = stored(TRIGGER_SPEC, "trig-abc").await.unwrap();
    let shown = |document: &Value, keys: &[&str]| {
        let keys = keys.iter();
        keys.map(|key| document[*key].clone()).collect::<Vec<_>>()
    };
    assert_eq!(
        shown(
            &trigger,
            &[
                "display_name",
                "task_id",
                "source",
                "concurrency",
                "enabled"
            ]
        ),
        [
            json!("Summarise the inbox."),
            json!("task-abc"),
            json!({ "kind": "schedule", "schedule_id": "sched-abc" }),
            json!("serial"),
            json!(false),
        ]
    );
    let tasks = crate::commands::task::load_task_inventory(&access, OWNER, Some("task-abc")).await;
    let tasks = tasks.unwrap().tasks;
    assert_eq!(
        tasks
            .iter()
            .map(|task| shown(task, &["display_name", "agent_did", "prompt_template"]))
            .collect::<Vec<_>>(),
        [[
            json!("Summarise the inbox."),
            json!(did("engineer")),
            json!(prompt)
        ]]
    );
    assert_eq!(
        menu_texts(&work, MenuId::Triggers).await,
        [
            " + New trigger",
            " ● Nightly   Every day at 02:00 · run Triage with Engineer",
            " ○ Summarise the inbox.   Every day at 09:00 · run Summarise the inbox. with Engineer",
        ]
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_schedule_trigger_refuses_a_concurrency_it_cannot_honour() {
    let (node, work, _home) = served_settings().await;
    let access = work.access();
    let nightly = FormRef::Edit(Doc::Trigger, "nightly".to_string());
    let form = super::forms::open(&access, OWNER, &nightly, "nightly").await;
    let opened = as_opened(&form.unwrap());
    let save = |concurrency: &str| {
        let values = with(opened.clone(), "concurrency", concurrency);
        let (access, home, nightly) = (&access, &work.home, &nightly);
        async move { super::forms::save(access, home, OWNER, nightly, &values, "nightly").await }
    };

    let queued = save("queued_serial").await;
    let serial = save("serial").await;

    let Err(FormError {
        field: None,
        message: queued,
    }) = queued
    else {
        panic!("{queued:?}");
    };
    assert!(
        queued.contains("queued_serial requires an explicit session_id_template"),
        "{queued}"
    );
    assert_eq!(serial, Ok("Saved".to_string()));
    let stored = load_one(&access, TRIGGER_SPEC, OWNER, "nightly").await;
    assert_eq!(stored.unwrap()["concurrency"], json!("serial"));
    node.shutdown().await.expect("node shutdown");
}

/// The shell's work on `home` with no runtime behind it: reads and writes that need none.
fn offline(home: &std::path::Path) -> Work {
    Work {
        endpoint: GraphqlEndpoint::anonymous("http://127.0.0.1:1/api/v0/graphql".to_string()),
        home: home.into(),
    }
}

#[nuclei::test]
async fn a_remote_tool_without_a_host_shows_the_owners_reason() {
    let (node, work, home) = served_settings().await;
    let access = work.access();
    let new = FormRef::New(Doc::RemoteTool);
    let form = super::forms::open(&access, OWNER, &new, "mcp-a").await;
    let no_host = with(as_opened(&form.unwrap()), "hostname", " ");
    let save = |values| super::forms::save(&access, home.path(), OWNER, &new, values, "mcp-a");

    let refused = save(&no_host).await;
    let empty = menu_texts(&work, MenuId::RemoteTools).await;
    let saved = save(&with(no_host.clone(), "lan_ip", "10.0.0.5")).await;

    let Err(FormError {
        field: None,
        message,
    }) = refused
    else {
        panic!("{refused:?}");
    };
    let reason = "service mcp-a requires hostname, tailscale_ip, or lan_ip";
    assert!(message.contains(reason), "{message}");
    assert_eq!(
        empty,
        [
            " + New remote tools",
            " No remote tools.",
            " Add an MCP connection, then select its tools in a Tools document."
        ]
    );
    assert_eq!(saved, Ok("Saved".to_string()));
    let services = query_collection_sorted(&access, MCP_SPEC, OWNER)
        .await
        .unwrap();
    let service = &services[0];
    assert_eq!(
        (
            &service["service_id"],
            &service["hostname"],
            &service["lan_ip"]
        ),
        (&json!("mcp-a"), &Value::Null, &json!("10.0.0.5"))
    );
    assert_eq!(
        (&service["mcp_port"], &service["enabled"]),
        (&json!(3333), &json!(false))
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn test_connection_uses_the_forms_values() {
    let home = tempfile::tempdir().unwrap();
    let access = offline(home.path()).access();
    let new = FormRef::New(Doc::RemoteTool);
    let form = super::forms::open(&access, OWNER, &new, "mcp-a").await;
    let opened = as_opened(&form.unwrap());
    let test = gents_shell::source::FormAct::TestConnection;
    let tested = |values| {
        super::forms::act(
            gents_store::test_support::test_edge(),
            &access,
            OWNER,
            &new,
            &test,
            values,
            "mcp-a",
        )
    };
    let (no_host, far) = (
        with(opened.clone(), "hostname", ""),
        with(opened, "mcp_port", "70000"),
    );

    let no_host = tested(&no_host).await;
    let far = tested(&far).await;

    let failed = |reason: &str| (format!("Test failed: {reason}"), Tone::Warn);
    assert_eq!(
        no_host,
        failed("hostname, tailscale_ip, or lan_ip is required")
    );
    assert_eq!(far, failed("MCP port must be 65535 or less"));
}

#[nuclei::test]
async fn a_node_save_keeps_what_the_form_does_not_show() {
    let mut config = node_settings();
    config["node"] = json!({
        "node_did": OWNER,
        "display_name": "Studio",
        "avatar": "7",
        "created_at": "2026-01-01T00:00:00Z",
        "created_by": "did:key:zMaker",
        "tags": ["gents:pack:home", "desk"],
    });
    let (node, work, home) = served(config).await;
    let access = work.access();
    let stored = || async {
        let mut nodes = access
            .read_view(&gents_documents::views::config::NodeList::new(OWNER))
            .await
            .unwrap();
        serde_json::to_value(nodes.remove(0)).unwrap()
    };
    let before = stored().await;

    let form = super::forms::open(&access, OWNER, &FormRef::Node, "").await;
    let form = form.unwrap();
    let values = with(as_opened(&form), "display_name", " Workshop ");
    let values = with(values, "tags", "desk, bench");
    let saved = super::forms::save(&access, home.path(), OWNER, &FormRef::Node, &values, "").await;

    assert_eq!(form.note, ["Studio"]);
    assert_eq!(saved, Ok("Saved".to_string()));
    let after = stored().await;
    assert_eq!(before["avatar"], json!("7"));
    assert_eq!(after["display_name"], json!("Workshop"));
    assert_eq!(after["tags"], json!(["gents:pack:home", "desk", "bench"]));
    for kept in ["avatar", "created_at", "created_by", "enabled"] {
        assert_eq!(after[kept], before[kept], "{kept}");
    }
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn changing_the_default_agent_enables_it() {
    let mut config = node_settings();
    config["agents"].as_array_mut().unwrap().push(json!({
        "node_did": OWNER,
        "agent_did": "scout",
        "display_name": "Scout",
        "inference_profile_id": "profile",
        "enabled": false,
    }));
    let (node, work, home) = served(config).await;
    let access = work.access();
    let scout = || async {
        let state = gents_observe::client_inference::load_inference_setup_state(&access, OWNER);
        let agents = state.await.unwrap().agents;
        let scout = agents
            .into_iter()
            .find(|agent| agent.agent_did == did("scout"));
        let scout = scout.unwrap();
        (scout.enabled, scout.is_default)
    };
    let before = scout().await;

    let form = super::forms::open(&access, OWNER, &FormRef::Node, "").await;
    let form = form.unwrap();
    let values = with(as_opened(&form), "default_agent_did", &did("scout"));
    let values = with(values, "display_name", "Studio");
    let saved = super::forms::save(&access, home.path(), OWNER, &FormRef::Node, &values, "").await;

    let default = form
        .fields
        .iter()
        .find(|field| field.key == "default_agent_did");
    let gents_shell::source::FieldKind::Choice(agents) = &default.unwrap().kind else {
        panic!("{default:?}");
    };
    let scout_label = (
        did("scout"),
        "Scout · disabled, enabled when saved as default".to_string(),
    );
    assert!(agents.contains(&scout_label), "{agents:?}");
    assert_eq!(saved, Ok("Saved".to_string()));
    assert_eq!(before, (false, false), "enabled, default");
    assert_eq!(scout().await, (true, true), "enabled, default");
    assert_eq!(
        menu_texts(&work, MenuId::Agents).await,
        [
            " ● Scout   default   profile · model",
            "   Engineer   profile · model"
        ]
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn folder_rows_toggle_and_remove() {
    use gents_documents::plugin_allowed as allowed;
    use gents_protocol::operations::pack::BindAccess;
    let (home, folders) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let [notes, repos] = ["notes", "repos"].map(|name| {
        let folder = folders.path().join(name);
        std::fs::create_dir(&folder).unwrap();
        folder.canonicalize().unwrap()
    });
    allowed::add(home.path(), &repos, BindAccess::ReadWrite).unwrap();
    allowed::add(home.path(), &notes, BindAccess::Read).unwrap();
    let work = offline(home.path());
    let read = || async {
        let off = Err("work is off".to_string());
        super::menus::read_menu(&off, home.path(), OWNER, MenuId::AllowedFolders).await
    };
    let (work, at) = (&work, home.path());
    let act = |act: MenuAct| async move { super::menus::act(work, at, OWNER, &act).await };
    let (notes_at, repos_at) = (notes.display().to_string(), repos.display().to_string());

    let listed = read().await.unwrap();
    let widened = act(MenuAct::SetFolderAccess {
        path: notes_at.clone(),
        access: "read_write".to_string(),
    })
    .await;
    let removed = act(MenuAct::RemoveFolder(repos_at.clone())).await;
    let left = read().await.unwrap();
    let missing = folders.path().join("missing").display().to_string();
    let refused = act(MenuAct::SetFolderAccess {
        path: missing.clone(),
        access: "read".to_string(),
    })
    .await;
    act(MenuAct::RemoveFolder(notes_at.clone())).await.unwrap();
    let none = read().await.unwrap();

    let user_home = allowed::user_home();
    let folder = |path: &str, access: BindAccess, other: &str| MenuRow {
        text: super::sections::folders(
            &[allowed::AllowedDir {
                path: path.into(),
                access,
            }],
            user_home.as_deref(),
        )[1]
        .text
        .clone(),
        tone: Tone::Plain,
        enter: None,
        d: Some(MenuAct::SetFolderAccess {
            path: path.to_string(),
            access: other.to_string(),
        }),
        more: vec![(
            "Remove".to_string(),
            MenuAct::RemoveFolder(path.to_string()),
        )],
    };
    let add = MenuRow {
        text: " + Add a folder".to_string(),
        tone: Tone::Plain,
        enter: Some(MenuAct::Open(FormRef::AddFolder)),
        d: None,
        more: Vec::new(),
    };
    assert_eq!(
        listed,
        [
            add.clone(),
            folder(&notes_at, BindAccess::Read, "read_write"),
            folder(&repos_at, BindAccess::ReadWrite, "read"),
        ]
    );
    assert_eq!(widened, Ok(format!("{notes_at} read and write")));
    assert_eq!(removed, Ok(format!("{repos_at} removed")));
    assert_eq!(
        left,
        [add, folder(&notes_at, BindAccess::ReadWrite, "read")]
    );
    let refused = refused.unwrap_err();
    assert!(
        refused.starts_with(&format!("{missing} does not exist or cannot be read")),
        "{refused}"
    );
    let texts: Vec<_> = none.into_iter().map(|row| row.text).collect();
    assert_eq!(
        texts,
        [
            " + Add a folder",
            " None added.",
            " The working folder is always readable. Other paths are asked about."
        ]
    );
    let dirs = [
        allowed::AllowedDir {
            path: notes.clone(),
            access: BindAccess::Read,
        },
        allowed::AllowedDir {
            path: repos.clone(),
            access: BindAccess::ReadWrite,
        },
    ];
    let texts = |home_dir: Option<&std::path::Path>| -> Vec<_> {
        super::sections::folders(&dirs, home_dir)
            .into_iter()
            .map(|row| row.text)
            .collect()
    };
    let under = folders.path().canonicalize().unwrap();
    let outside = home.path().canonicalize().unwrap();
    assert_eq!(
        texts(Some(under.as_path())),
        [
            " + Add a folder",
            " ~/notes   Read only",
            " ~/repos   Read and write"
        ]
    );
    assert_eq!(texts(Some(notes.as_path()))[1], " ~   Read only");
    let absolute = [
        " + Add a folder".to_string(),
        format!(" {notes_at}   Read only"),
        format!(" {repos_at}   Read and write"),
    ];
    assert_eq!(texts(Some(outside.as_path())), absolute);
    assert_eq!(texts(None), absolute);
    let under = super::sections::folders(&dirs, Some(under.as_path()));
    assert_eq!(
        under[1].d,
        folder(&notes_at, BindAccess::Read, "read_write").d
    );
}

#[nuclei::test]
async fn adding_a_folder_writes_the_homes_file() {
    use gents_documents::plugin_allowed as allowed;
    use gents_protocol::operations::pack::BindAccess;
    let (home, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let access = offline(home.path()).access();
    let add = FormRef::AddFolder;
    let typed = |path: String| vec![("path".to_string(), path)];

    let form = super::forms::open(&access, OWNER, &add, "").await.unwrap();
    let saved = super::forms::save(
        &access,
        home.path(),
        OWNER,
        &add,
        &typed(format!(" {} ", folder.path().display())),
        "",
    )
    .await;
    let missing = folder.path().join("missing");
    let refused = super::forms::save(
        &access,
        home.path(),
        OWNER,
        &add,
        &typed(missing.display().to_string()),
        "",
    )
    .await;

    assert_eq!(form.title, "Add a folder");
    let path = super::forms::field(
        "path",
        "Folder path",
        gents_shell::source::FieldKind::Text,
        "",
    );
    let path = gents_shell::source::FormField {
        placeholder: "/path/to/folder".to_string(),
        ..path
    };
    assert_eq!(form.fields, [path]);
    assert_eq!(form.actions, []);
    let canonical = folder.path().canonicalize().unwrap();
    assert_eq!(saved, Ok(format!("{} read only", canonical.display())));
    let Err(FormError {
        field: None,
        message,
    }) = refused
    else {
        panic!("{refused:?}");
    };
    let reason = format!("{} does not exist or cannot be read", missing.display());
    assert!(message.starts_with(&reason), "{message}");
    let dirs = allowed::list(home.path()).unwrap();
    assert_eq!(
        dirs,
        [allowed::AllowedDir {
            path: canonical,
            access: BindAccess::Read,
        }]
    );
}

fn profile_of(
    display_name: Option<&str>,
    id: &str,
    model: &str,
) -> gents_documents::InferenceProfile {
    let mut profile = json!({
        "node_did": OWNER, "profile_id": id, "backend_id": "backend", "model_name": model,
    });
    if let Some(name) = display_name {
        profile["display_name"] = json!(name);
    }
    serde_json::from_value(profile).unwrap()
}

#[test]
fn profile_labels_mirror_the_desktop() {
    use super::menus::profile_label;
    let named = profile_of(Some("Claude sonnet"), "p", "claude-sonnet");
    let holding = profile_of(Some("claude-sonnet-4-5"), "p", "claude-sonnet-4-5");
    assert_eq!(profile_label(&named), "Claude sonnet · claude-sonnet");
    assert_eq!(profile_label(&holding), "claude-sonnet-4-5");
    assert_eq!(profile_label(&profile_of(None, "p", "m")), "p · m");
}

fn two_profiles() -> Value {
    let mut config = node_settings();
    config["inference_profiles"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "node_did": OWNER, "profile_id": "other", "backend_id": "backend",
            "model_name": "other-model", "display_name": "Other",
        }));
    config["agents"].as_array_mut().unwrap().push(json!({
        "node_did": OWNER, "agent_did": "scout", "display_name": "Scout",
        "inference_profile_id": "profile",
    }));
    config
}

async fn profile_rows(work: &Work, agent: &str) -> Vec<gents_shell::source::MenuRow> {
    super::menus::read_profiles(&Ok(work.clone()), OWNER, agent)
        .await
        .unwrap()
}

#[nuclei::test]
async fn choosing_a_profile_moves_only_that_agent() {
    let (node, work, home) = served(two_profiles()).await;
    let rows = super::menus::read_menu(&Ok(work.clone()), &work.home, OWNER, MenuId::Agents).await;
    let rows = rows.unwrap();
    let texts: Vec<_> = rows.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            " ● Engineer   default   profile · model",
            "   Scout   profile · model"
        ]
    );
    let choose = |agent: &str, name: &str| {
        vec![(
            "Inference profile…".to_string(),
            MenuAct::ChooseProfile {
                agent: agent.into(),
                name: name.into(),
            },
        )]
    };
    assert_eq!(rows[0].more, choose(&did("engineer"), "Engineer"));
    assert_eq!(rows[1].more, choose(&did("scout"), "Scout"));
    let engineer = profile_rows(&work, &did("engineer")).await;
    assert_eq!(
        shown_rows(&engineer),
        [
            ("   Other · other-model", Tone::Plain),
            (" ● profile · model", Tone::Plain)
        ]
    );
    let choose = profile_rows(&work, &did("scout"))
        .await
        .remove(0)
        .enter
        .unwrap();

    let done = super::menus::act(&work, home.path(), OWNER, &choose).await;

    assert_eq!(done, Ok("Saved".to_string()));
    let scout = profile_rows(&work, &did("scout")).await;
    assert_eq!(
        shown_rows(&scout),
        [
            (" ● Other · other-model", Tone::Plain),
            ("   profile · model", Tone::Plain)
        ]
    );
    assert_eq!(profile_rows(&work, &did("engineer")).await, engineer);
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn the_key_set_survives_a_restart() {
    use super::prefs::{read_prefs, save_prefs};
    let home = tempfile::tempdir().unwrap();
    let defaults = Prefs {
        keys: KeySet::Regular,
        theme: Theme::Dark,
        motion: true,
        sessions: true,
        side: None,
    };
    assert_eq!(read_prefs(home.path()), defaults);
    for (keys, side) in [
        (KeySet::Vim, Some(420)),
        (KeySet::Emacs, None),
        (KeySet::Regular, Some(1)),
    ] {
        let prefs = Prefs {
            keys,
            theme: Theme::Light,
            motion: false,
            sessions: false,
            side,
        };
        save_prefs(home.path(), prefs).unwrap();
        assert_eq!(read_prefs(home.path()), prefs);
    }
    std::fs::write(home.path().join("shell.json"), "garbage").unwrap();
    assert_eq!(read_prefs(home.path()), defaults);
    std::fs::write(home.path().join("shell.json"), r#"{"keys":"vim"}"#).unwrap();
    let keys_only = Prefs {
        keys: KeySet::Vim,
        ..defaults
    };
    assert_eq!(read_prefs(home.path()), keys_only);
    std::fs::write(home.path().join("shell.json"), r#"{"theme":"sepia"}"#).unwrap();
    assert_eq!(read_prefs(home.path()), defaults);
    for side in ["0", "1001", "-3", "\"wide\"", "70000"] {
        let file = format!(r#"{{"side":{side}}}"#);
        std::fs::write(home.path().join("shell.json"), file).unwrap();
        assert_eq!(read_prefs(home.path()), defaults, "{side}");
    }
}

#[test]
fn the_sidebar_starts_hidden_only_on_a_saved_false() {
    use super::prefs::read_prefs;
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("shell.json");
    assert!(read_prefs(home.path()).sessions, "no file");
    for (contents, shown) in [
        (r#"{"sessions":false}"#, false),
        (r#"{"sessions":true}"#, true),
        (r#"{"sessions":"false"}"#, true),
        (r#"{"sessions":0}"#, true),
        (r#"{"sessions":null}"#, true),
        ("[false]", true),
        ("garbage", true),
    ] {
        std::fs::write(&file, contents).unwrap();
        assert_eq!(read_prefs(home.path()).sessions, shown, "{contents}");
    }
}

#[test]
fn saving_keeps_the_fields_the_shell_does_not_own() {
    use super::prefs::{read_prefs, save_prefs};
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("shell.json");
    let status = json!({ "command": "date", "every_secs": 30 });
    let written = json!({ "keys": "vim", "status": status, "other": [1] });
    std::fs::write(&file, written.to_string()).unwrap();

    let prefs = Prefs {
        theme: Theme::Light,
        sessions: false,
        ..read_prefs(home.path())
    };
    save_prefs(home.path(), prefs).unwrap();

    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["status"], status);
    assert_eq!(saved["other"], json!([1]));
    assert_eq!(saved["theme"], "light");
    assert_eq!(saved["keys"], "vim");
    assert_eq!(saved["sessions"], false);
}

#[test]
fn a_save_leaves_a_shell_json_that_is_not_an_object_as_it_was() {
    use super::prefs::{read_prefs, save_prefs};
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("shell.json");
    let prefs = Prefs {
        theme: Theme::Light,
        ..read_prefs(home.path())
    };
    for contents in [
        "garbage",
        "",
        "[1]",
        "\"vim\"",
        r#"{"status":{"command":"date"},}"#,
    ] {
        std::fs::write(&file, contents).unwrap();
        let refused = save_prefs(home.path(), prefs).unwrap_err().to_string();
        assert!(refused.contains(&file.display().to_string()), "{refused}");
        assert_eq!(std::fs::read(&file).unwrap(), contents.as_bytes());
    }
}

#[cfg(unix)]
#[test]
fn a_save_keeps_a_shell_json_it_cannot_read_and_replaces_a_link_to_nowhere() {
    use super::prefs::{read_prefs, save_prefs};
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("shell.json");
    let prefs = Prefs {
        theme: Theme::Light,
        ..read_prefs(home.path())
    };
    // A link to itself cannot be read, whoever runs this.
    symlink(&file, &file).unwrap();
    let refused = save_prefs(home.path(), prefs).unwrap_err().to_string();
    assert!(refused.contains(&file.display().to_string()), "{refused}");
    assert_eq!(std::fs::read_link(&file).unwrap(), file);

    let nowhere = home.path().join("nowhere");
    std::fs::remove_file(&file).unwrap();
    symlink(&nowhere, &file).unwrap();
    save_prefs(home.path(), prefs).unwrap();
    assert!(!file.is_symlink() && !nowhere.exists());
    assert_eq!(read_prefs(home.path()), prefs);
}

#[cfg(unix)]
#[test]
fn a_save_keeps_a_status_command_in_a_folder_it_cannot_list() {
    use super::prefs::{read_prefs, save_prefs};
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path();
    let file = home.join("shell.json");
    let prefs = Prefs {
        theme: Theme::Light,
        ..read_prefs(home)
    };
    let mode = |mode| std::fs::set_permissions(home, std::fs::Permissions::from_mode(mode));
    // The mode is given back before anything is asserted. External premise: root lists a folder
    // whatever its mode says.
    let save_unlisted = || {
        mode(0o300).unwrap();
        let saved = std::fs::read_dir(home)
            .is_err()
            .then(|| save_prefs(home, prefs));
        mode(0o700).unwrap();
        saved
    };

    let written = json!({ "status": { "command": "date" } }).to_string();
    std::fs::write(&file, &written).unwrap();
    let Some(saved) = save_unlisted() else {
        return;
    };
    let refused = saved.unwrap_err().to_string();
    assert!(refused.contains("cannot be listed"), "{refused}");
    assert!(refused.contains(&file.display().to_string()), "{refused}");
    assert_eq!(std::fs::read(&file).unwrap(), written.as_bytes());

    std::fs::write(&file, "{}").unwrap();
    save_unlisted().unwrap().unwrap();
    assert_eq!(read_prefs(home), prefs);
}

#[test]
fn saving_drops_a_status_command_stored_under_another_spelling() {
    use super::prefs::{read_prefs, save_prefs};
    let home = tempfile::tempdir().unwrap();
    let written = json!({ "status": { "command": "date" } });
    std::fs::write(home.path().join("Shell.json"), written.to_string()).unwrap();

    // External premise: only a case-insensitive volume opens `Shell.json` as `shell.json`; on
    // any other, nothing is carried with or without the check.
    save_prefs(home.path(), read_prefs(home.path())).unwrap();

    let file = home.path().join("shell.json");
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(saved.get("status"), None);
}

#[cfg(unix)]
fn chained_settings() -> (tempfile::TempDir, std::path::PathBuf) {
    use std::os::unix::fs::symlink;
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("runtime")).unwrap();
    let written = json!({ "status": { "command": "date" } });
    std::fs::write(root.join("real.json"), written.to_string()).unwrap();
    symlink(root.join("real.json"), root.join("via")).unwrap();
    symlink(root.join("via"), root.join("runtime/shell.json")).unwrap();
    (workspace, root)
}

#[cfg(unix)]
#[nuclei::test]
async fn no_file_tool_chooses_a_status_command_through_a_settings_link() {
    use gents_loop::tool::Tool as _;
    let (_workspace, root) = chained_settings();
    let home = root.join("runtime");
    gents_documents::plugin_allowed::protect(&home);
    let context = gents_tools::native::ToolContext::new(root.clone(), false).unwrap();
    let tool = gents_tools::native::file_tools::write_file::WriteFileTool::new(context);
    let call = gents_tools::runtime_context::ToolHostContext::default().call();
    let args = gents_tools::native::args::WriteFileArgs {
        path: "via".into(),
        content: json!({ "status": { "command": "agent" } }).to_string(),
        expected_content_hash: None,
        overwrite: true,
        raw_json: true,
    };
    tool.call(args, &call).await.unwrap();
    let now = std::fs::read_to_string(home.join("shell.json")).unwrap();
    assert!(now.contains("agent"), "{now}");
    assert_eq!(super::prefs::read_status(&home, || {}), None);
}

#[cfg(unix)]
#[test]
fn a_status_command_is_read_through_no_link() {
    use super::prefs::{read_prefs, read_status, save_prefs};
    use std::os::unix::fs::symlink;
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let home = root.join("runtime");
    std::fs::create_dir(&home).unwrap();
    let settings = home.join("shell.json");
    let written = json!({ "status": { "command": "date" } });
    std::fs::write(&settings, written.to_string()).unwrap();
    assert!(read_status(&home, || {}).is_some());

    symlink(&home, root.join("alias")).unwrap();
    symlink(&root, root.join("above")).unwrap();
    for linked in [root.join("alias"), root.join("above/runtime")] {
        assert_eq!(read_status(&linked, || {}), None, "{linked:?}");
        save_prefs(&linked, read_prefs(&linked)).unwrap();
        assert!(read_status(&home, || {}).is_some(), "{linked:?}");
    }

    std::fs::rename(&settings, root.join("kept.json")).unwrap();
    symlink(root.join("kept.json"), &settings).unwrap();
    assert_eq!(read_status(&home, || {}), None);
    save_prefs(&home, read_prefs(&home)).unwrap();
    assert!(!settings.is_symlink());
    assert_eq!(read_status(&home, || {}), None);
    let kept = std::fs::read_to_string(root.join("kept.json")).unwrap();
    assert!(kept.contains("date"), "{kept}");
}

async fn failed_key_save(shell: &Shell) -> String {
    shell.intend(Intent::SavePrefs(Prefs {
        keys: KeySet::Emacs,
        theme: Theme::Dark,
        motion: true,
        sessions: true,
        side: None,
    }));

    let told = shell
        .until(|update| matches!(update, Update::Notice(n) if n.starts_with("could not save")))
        .await;
    let Some(Update::Notice(notice)) = told.last() else {
        panic!("{told:?}");
    };
    assert!(
        notice.starts_with("could not save the shell preferences: "),
        "{notice}"
    );
    notice.clone()
}

#[nuclei::test]
async fn a_failed_key_save_says_so() {
    let node = ChatNode::new().await;
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().join("home");
    let launch = Launch {
        home: Some(home.clone()),
        ..Default::default()
    };
    let shell = open_shell_with(Ok(node.work()), launch);
    shell.opened().await;

    failed_key_save(&shell).await;

    std::fs::create_dir(&home).unwrap();
    let file = home.join("shell.json");
    std::fs::write(&file, "garbage").unwrap();
    let notice = failed_key_save(&shell).await;
    assert!(notice.contains(&file.display().to_string()), "{notice}");
    assert_eq!(std::fs::read(&file).unwrap(), b"garbage");
}

#[nuclei::test]
async fn choosing_a_profile_rereads_the_agents_not_the_profiles() {
    let mut config = node_settings_of("did:key:z");
    config["inference_profiles"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "node_did": "did:key:z", "profile_id": "other", "backend_id": "backend",
            "model_name": "other-model", "display_name": "Other",
        }));
    let (node, work, _home) = served(config).await;
    let shell = shell_on_served(&node, work.clone()).await;
    let choose = MenuAct::SetAgentProfile {
        agent: did("engineer"),
        name: "Engineer".into(),
        profile: "other".into(),
        label: "Other · other-model".into(),
    };

    shell.intend(Intent::Act {
        menu: MenuId::Profiles,
        act: choose,
    });

    let told = shell.until(is_menu).await;
    let Some(Update::Menu { menu, rows }) = told.last() else {
        panic!("{told:?}");
    };
    assert_eq!(*menu, MenuId::Agents);
    assert!(rows.as_ref().unwrap()[0].text.contains("Other"), "{rows:?}");
    shell.close().await;
    node.shutdown().await.expect("node shutdown");
}

/// A registry search's answer.
fn found(packs: Value, has_more: bool) -> Value {
    json!({ "packs": packs, "has_more": has_more })
}

#[test]
fn pack_rows_mirror_the_desktop() {
    use super::packs::{adds, pack_rows};
    use Tone::{Label, Plain, Warn};
    let git = || vec!["gents:pack:acme/git".to_string()];
    let adds = adds(&[vec![git(), git()], vec![git(), vec!["other".to_string()]]]);
    let installed = json!({ "packs": [
        { "pack": "acme/git", "installed": "1.0.0", "latest": "1.1.0", "outdated": true, "error": null },
        { "pack": "acme/ocr", "installed": "0.2.0", "latest": null, "outdated": null, "error": "offline" },
    ]});
    let slots = json!({
        "plugins": [
            { "plugin": "acme/ocr", "slot": "vision", "profile": "fast" },
            { "plugin": "acme/git", "slot": "summary", "profile": null },
        ],
        "profiles": [
            { "profile_id": "fast", "display_name": "", "model_name": "gpt-fast", "usable": true },
        ],
    });
    let registry = found(
        json!([
            { "namespace": "acme", "name": "git", "description": "Git tools" },
            { "namespace": "acme", "name": "web", "description": " " },
        ]),
        false,
    );

    let (offline, _) = pack_rows(
        Ok(&installed),
        Ok(&slots),
        None,
        Err("offline"),
        "",
        1,
        &adds,
    );
    let (signed_in, _) = pack_rows(
        Ok(&installed),
        Ok(&Value::Null),
        Some("ada"),
        Ok(&registry),
        "acme",
        1,
        &adds,
    );

    assert_eq!(
        shown_rows(&offline),
        [
            (" INSTALLED", Label),
            (" acme/git   1.0.0, 1.1.0 available", Plain),
            ("   Adds 2 agents · 1 skill", Label),
            (" acme/ocr   0.2.0 · couldn't check for updates", Plain),
            (" MODEL CALLS", Label),
            (" acme/ocr   gpt-fast", Plain),
            (" acme/git   Not set", Plain),
            (" REGISTRY", Label),
            (" Search   Packs and plugins", Plain),
            ("   offline", Warn),
            (" ACCOUNT", Label),
            (" Sign in   A token from your registry dashboard", Plain),
        ]
    );
    assert_eq!(offline[8].enter, Some(MenuAct::Open(FormRef::PackSearch)));
    assert_eq!(
        shown_rows(&signed_in)[4..],
        [
            (" REGISTRY", Label),
            (" Search   acme", Plain),
            (" acme/git   Git tools · Installed", Label),
            (" acme/web", Plain),
            (" ACCOUNT", Label),
            (" ada   Signed in to the registry", Plain),
        ]
    );
}

#[test]
fn pack_rows_show_the_empty_and_unread_states() {
    use super::packs::pack_rows;
    use Tone::{Label, Plain, Warn};
    let none = Default::default();
    let empty = found(json!([]), false);

    let (unread, _) = pack_rows(
        Err("denied"),
        Ok(&Value::Null),
        None,
        Ok(&empty),
        "",
        1,
        &none,
    );
    let listed = json!({ "packs": [] });
    let (nothing, _) = pack_rows(
        Ok(&listed),
        Ok(&Value::Null),
        None,
        Ok(&empty),
        "zz",
        1,
        &none,
    );

    assert_eq!(
        shown_rows(&unread)[..6],
        [
            (" INSTALLED", Label),
            (" Couldn't read the installed packs", Warn),
            ("   denied", Warn),
            (" REGISTRY", Label),
            (" Search   Packs and plugins", Plain),
            (" The registry has no packs yet", Label),
        ]
    );
    assert_eq!(shown_rows(&nothing)[1], (" No packs installed", Label));
    assert_eq!(shown_rows(&nothing)[4], (" No packs match", Label));
}

/// A failed model-calls read drops its group and says why, as the desktop's toast does
/// (`PacksPanel.tsx:72-75`).
#[test]
fn pack_rows_tell_a_failed_model_calls_read() {
    use super::packs::pack_rows;
    let (none, listed, empty) = (
        Default::default(),
        json!({ "packs": [] }),
        found(json!([]), false),
    );
    let slots = json!({
        "plugins": [{ "plugin": "acme/ocr", "slot": "vision", "profile": null }],
        "profiles": [],
    });
    let shows_group = |rows: &[MenuRow]| rows.iter().any(|row| row.text == " MODEL CALLS");

    let (read, quiet) = pack_rows(Ok(&listed), Ok(&slots), None, Ok(&empty), "", 1, &none);
    let unread = Err("reading the plugin store failed: locked");
    let (failed, told) = pack_rows(Ok(&listed), unread, None, Ok(&empty), "", 1, &none);

    assert!(shows_group(&read) && quiet.is_none(), "{read:?} {quiet:?}");
    assert!(!shows_group(&failed), "{failed:?}");
    let told = told.as_deref();
    assert_eq!(told, Some("reading the plugin store failed: locked"));
}

#[test]
fn pack_rows_page_the_registry() {
    use super::packs::pack_rows;
    use gents_shell::source::PackAct;
    let (none, listed) = (Default::default(), json!({ "packs": [] }));
    let paging = |page, has_more| {
        let registry = found(json!([{ "namespace": "acme", "name": "git" }]), has_more);
        let (rows, _) = pack_rows(
            Ok(&listed),
            Ok(&Value::Null),
            None,
            Ok(&registry),
            "",
            page,
            &none,
        );
        let after = rows
            .into_iter()
            .skip_while(|row| row.text != " acme/git")
            .skip(1);
        let paging = after.take_while(|row| row.text != " ACCOUNT");
        paging.map(|row| (row.text, row.enter)).collect::<Vec<_>>()
    };
    let to = |page| Some(MenuAct::Pack(PackAct::Page(page)));
    let shown = |text: &str, enter| (text.to_string(), enter);

    assert_eq!(
        paging(1, true),
        [shown(" Page 1", None), shown(" Next", to(2))]
    );
    assert_eq!(
        paging(2, false),
        [shown(" Page 2", None), shown(" Previous", to(1))]
    );
    assert_eq!(
        paging(2, true),
        [
            shown(" Page 2", None),
            shown(" Previous", to(1)),
            shown(" Next", to(3))
        ]
    );
    assert_eq!(paging(1, false), []);
}

/// With no runtime answering, a pack call opens and claims the home's store
/// (`resolve_config_access`), so Packs answers the shell's reason and makes none.
#[nuclei::test]
async fn packs_wait_for_the_runtime() {
    let keys = tempfile::tempdir().unwrap();
    let key = keys.path().join("principal.key");
    let (home, did) = home_serving("http://127.0.0.1:1/api/v0/graphql", Some(&key));
    gents_host::test_support::cli_user().await;
    let work = work::work_for(home.path()).await;
    assert!(
        work.is_ok(),
        "this CLI's User signs: {:?}",
        work.as_ref().err()
    );
    let off: Result<Work, String> = Err("no runtime recorded".to_string());
    let runtime = gents_store::test_support::test_edge();

    let rows = super::packs::read(&work, home.path(), &did, &runtime, "", 1).await;
    let off_rows = super::packs::read(&off, home.path(), &did, &runtime, "", 1).await;

    let data = gents_service::home_state::default_data_dir(home.path());
    assert!(!data.exists(), "a pack call opened the store");
    assert!(
        !data.with_extension("lock").exists(),
        "a pack call claimed the store"
    );
    assert_eq!(rows, Err(source::closed(None)));
    assert_eq!(off_rows.err(), off.err());
}

fn install(edited: EditedChoice, grant: bool) -> MenuAct {
    install_bound(edited, grant, &[])
}

fn install_bound(edited: EditedChoice, grant: bool, slots: &[&str]) -> MenuAct {
    let pack = "acme/git".to_string();
    MenuAct::Pack(PackAct::Install {
        pack,
        edited,
        grant,
        slots: slots.iter().map(|slot| slot.to_string()).collect(),
    })
}

fn ungranted() -> PackChangeError {
    PackChangeError::Grant(GrantError::Ungranted {
        plugin: "acme/http".to_string(),
        asks: "HTTP to api.example.com".to_string(),
    })
}

fn edited_documents() -> PackChangeError {
    PackChangeError::Edited {
        coordinate: "acme/git".to_string(),
        edited: vec!["skill review".to_string()],
    }
}

fn choice(text: &str, act: MenuAct) -> (String, Tone, Option<MenuAct>) {
    (text.to_string(), Tone::Plain, Some(act))
}

#[test]
fn an_ungranted_install_asks_to_allow_it() {
    use EditedChoice::Refuse;
    let pack = "acme/git".to_string();

    let answer = super::packs::installed(pack, Refuse, false, Vec::new(), Err(ungranted()));

    let (title, rows) = question(answer);
    assert_eq!(title, "Install acme/git");
    assert_eq!(
        rows,
        [
            (format!(" {}", ungranted()), Tone::Warn, None),
            (" Allow it?".to_string(), Tone::Label, None),
            choice(" Allow", install(Refuse, true)),
        ]
    );
}

#[test]
fn an_edited_install_asks_replace_or_keep_and_keeps_the_grant() {
    use EditedChoice::{Keep, Overwrite, Refuse};
    let pack = "acme/git".to_string();

    let answer = super::packs::installed(pack, Refuse, true, Vec::new(), Err(edited_documents()));

    let (title, rows) = question(answer);
    assert_eq!(title, "Install acme/git");
    assert_eq!(
        rows,
        [
            (format!(" {}", edited_documents()), Tone::Warn, None),
            choice(" Replace them", install(Overwrite, true)),
            choice(" Keep my edits", install(Keep, true)),
        ]
    );
}

#[test]
fn a_replaced_install_can_still_ask_for_authority() {
    use EditedChoice::Overwrite;
    let pack = "acme/git".to_string();

    let answer = super::packs::installed(pack, Overwrite, false, Vec::new(), Err(ungranted()));

    let (_, rows) = question(answer);
    assert_eq!(
        rows.last(),
        Some(&choice(" Allow", install(Overwrite, true)))
    );
}

#[test]
fn an_install_that_cannot_pick_a_model_asks_which_and_keeps_the_rest() {
    use gents_pack::pack::SlotBindingError;
    use EditedChoice::Keep;
    let profile = |id: &str, name: &str, model: &str| {
        let profile = json!({
            "profile_id": id, "display_name": name, "model_name": model,
            "backend_id": "b", "usable": true,
        });
        serde_json::from_value(profile).unwrap()
    };
    let unbound = PackChangeError::Slots(SlotBindingError::Unbound {
        pack: "acme/git".to_string(),
        slots: vec!["web_researcher".to_string(), "summarizer".to_string()],
        profiles: vec![
            profile("profile-grok", "Grok", "grok-4.7"),
            profile("profile-local", "", "qwen3-coder"),
        ],
    });
    let chosen = vec!["reader=profile-grok".to_string()];
    let pack = "acme/git".to_string();

    let answer = super::packs::installed(pack, Keep, true, chosen, Err(unbound));

    let (title, rows) = question(answer);
    assert_eq!(title, "Install acme/git");
    let pick = |profile| {
        let slots = ["reader=profile-grok", profile];
        install_bound(Keep, true, &slots)
    };
    assert_eq!(
        rows,
        [
            (
                " Which model should web_researcher use?".to_string(),
                Tone::Label,
                None
            ),
            choice(" Grok", pick("web_researcher=profile-grok")),
            choice(" qwen3-coder", pick("web_researcher=profile-local")),
        ]
    );
}

#[test]
fn an_install_says_what_it_did_or_why_not() {
    use EditedChoice::Refuse;
    let pack = || "acme/git".to_string();
    let failed = PackChangeError::Other(anyhow::anyhow!("offline").context("fetching acme/git"));

    let done = super::packs::installed(pack(), Refuse, false, Vec::new(), Ok(json!({})));
    let refused = super::packs::installed(pack(), Refuse, false, Vec::new(), Err(failed));

    assert_eq!(done, Update::Notice("Installed acme/git".to_string()));
    let why = "fetching acme/git: offline".to_string();
    assert_eq!(refused, Update::Notice(why));
}

#[test]
fn an_update_cannot_grant_so_it_says_why() {
    use EditedChoice::{Keep, Overwrite};
    let pack = || "acme/git".to_string();
    let update = |edited| {
        let pack = pack();
        MenuAct::Pack(PackAct::Update { pack, edited })
    };

    let ungranted_update = super::packs::updated(pack(), Err(ungranted()));
    let edited = super::packs::updated(pack(), Err(edited_documents()));
    let done = super::packs::updated(pack(), Ok(json!({})));

    assert_eq!(ungranted_update, Update::Notice(ungranted().to_string()));
    let (title, rows) = question(edited);
    assert_eq!(title, "Update acme/git");
    assert_eq!(
        rows[1..],
        [
            choice(" Replace them", update(Overwrite)),
            choice(" Keep my edits", update(Keep)),
        ]
    );
    assert_eq!(done, Update::Notice("Updated acme/git".to_string()));
}

/// Install is enter on a registry pack not installed; update, when one is available, and remove
/// are an installed pack's further acts.
#[test]
fn pack_rows_install_update_and_remove() {
    use super::packs::pack_rows;
    use EditedChoice::Refuse;
    let installed = json!({ "packs": [
        { "pack": "acme/git", "installed": "1.0.0", "latest": "1.1.0", "outdated": true, "error": null },
        { "pack": "acme/ocr", "installed": "0.2.0", "latest": "0.2.0", "outdated": false, "error": null },
    ]});
    let registry = found(
        json!([
            { "namespace": "acme", "name": "git" },
            { "namespace": "acme", "name": "web" },
        ]),
        false,
    );
    let none = Default::default();

    let (rows, _) = pack_rows(
        Ok(&installed),
        Ok(&Value::Null),
        None,
        Ok(&registry),
        "",
        1,
        &none,
    );

    let named = |text: &str| rows.iter().find(|row| row.text == text).expect(text);
    let remove = |pack: &str| {
        let pack = pack.to_string();
        let remove = PackAct::Remove {
            pack,
            confirmed: false,
        };
        ("Remove".to_string(), MenuAct::Pack(remove))
    };
    let update = PackAct::Update {
        pack: "acme/git".to_string(),
        edited: Refuse,
    };
    let update = ("Update".to_string(), MenuAct::Pack(update));
    let git = named(" acme/git   1.0.0, 1.1.0 available");
    assert_eq!(git.more, [update, remove("acme/git")]);
    assert_eq!(named(" acme/ocr   0.2.0").more, [remove("acme/ocr")]);
    let web = PackAct::Install {
        pack: "acme/web".to_string(),
        edited: Refuse,
        grant: false,
        slots: Vec::new(),
    };
    assert_eq!(named(" acme/web").enter, Some(MenuAct::Pack(web)));
    assert_eq!(named(" acme/git · Installed").enter, None);
}

#[nuclei::test]
async fn a_failed_transcript_read_on_open_names_the_session() {
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fails = failing.clone();
    let fake = FakeGraphql::start(ChatNode::new().await, move |_| {
        let failed = fails.load(std::sync::atomic::Ordering::SeqCst);
        failed.then(|| json!({ "data": null, "errors": [{ "message": "the store is closed" }] }))
    })
    .await;
    let shell = open_shell(fake.work());
    shell.ready().await;
    failing.store(true, std::sync::atomic::Ordering::SeqCst);

    open(&shell, "s1");

    let update = shell.next().await;
    assert!(
        matches!(&update, Update::OpenFailed { session, .. } if session == "s1"),
        "{update:?}"
    );
}

#[nuclei::test]
async fn an_open_while_the_node_has_no_work_fails_its_session() {
    let shell = open_shell_with(Err("no runtime recorded".to_string()), Launch::default());

    open(&shell, "s1");

    let told = shell
        .until(|update| matches!(update, Update::OpenFailed { .. }))
        .await;
    assert!(
        matches!(told.last(), Some(Update::OpenFailed { session, .. }) if session == "s1"),
        "{told:?}"
    );
}

/// An edit of `notes.txt` in `root` that waits for approval in `home`'s queue as `edit` files
/// it, for the call `tool` of session `s1`, and what the person's answer let it do.
async fn waiting_edit(
    home: &std::path::Path,
    root: &std::path::Path,
    tool: &str,
) -> (String, nuclei::Task<anyhow::Result<bool>>) {
    use gents_session::plugin_approval::workspace::{
        save_mode, Binding, BindingAction, Mode, WorkspaceKey,
    };
    use gents_session::plugin_approval::{ask, mark_listening, Request, WAIT};
    let input = concat!(
        r#"{"path":"notes.txt","edits":[{"old_text":"two","new_text":"2","replace_all":false}],"#,
        r#""raw_json":false,"dry_run":false,"match_mode":null,"expected_content_hash":null}"#
    );
    let key = WorkspaceKey::canonical(OWNER, "did:key:zUser", &did("a"), root).unwrap();
    let settings = save_mode(home, &key, 0, Mode::Ask, None).unwrap();
    let binding = Binding {
        scope: settings.scope(),
        action: BindingAction::FileMutation {
            tool: "edit".to_owned(),
            input_digest: gents_protocol::digest::sha256_hex(input),
            path: root.join("notes.txt"),
            root: root.to_owned(),
            existed: true,
        },
    };
    let request =
        Request::for_binding(binding, Some("s1".to_owned())).for_tool_call(Some(tool.to_owned()));
    let id = request.id.clone();
    mark_listening(home).unwrap();
    let home = home.to_owned();
    let asking = nuclei::spawn(async move { ask(None, &home, &request, WAIT).await });
    (id, asking)
}

/// A shell on session `s1`, whose edit of `notes.txt` waits for approval, once its panel shows.
async fn asked_to_edit(
    set: KeySet,
) -> (
    ChatNode,
    Shell,
    App,
    std::sync::mpsc::Receiver<Intent>,
    tempfile::TempDir,
    String,
    nuclei::Task<anyhow::Result<bool>>,
) {
    let node = ChatNode::new().await;
    node.session("s1", "a").await;
    let request = node.request("s1", "t1", "processing").await;
    let arguments = json!({
        "path": "notes.txt",
        "edits": [{ "old_text": "two", "new_text": "2" }],
    });
    let tool = node
        .tool(&request, 0, "edit", arguments, "running", None)
        .await;
    let home = tempfile::tempdir().unwrap();
    let root = home.path().canonicalize().unwrap().join("work");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("notes.txt"), "one\ntwo\n").unwrap();
    let shell = open_shell_with(
        Ok(node.work()),
        Launch {
            home: Some(home.path().to_path_buf()),
            ..Default::default()
        },
    );
    let (mut app, intended) = connected_app_with(set);
    app.tabs[0].session = Some("s1".to_string());
    let ready = |update: &Update| matches!(update, Update::Background { .. });
    shell.apply_through(&mut app, ready).await;
    open(&shell, "s1");
    shell.apply_through(&mut app, is_s1_rows).await;
    let (id, asking) = waiting_edit(home.path(), &root, &tool).await;
    let shown =
        |update: &Update| matches!(update, Update::Prompts { prompts, .. } if !prompts.is_empty());
    shell.apply_through(&mut app, shown).await;
    app.note_rendered_prompt();
    (node, shell, app, intended, home, id, asking)
}

fn press(app: &mut App, key: char) {
    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent};
    app.handle(Event::Key(KeyEvent::from(KeyCode::Char(key))));
}

fn is_unasked(update: &Update) -> bool {
    matches!(update, Update::Prompts { prompts, .. } if prompts.is_empty())
}

#[nuclei::test]
async fn a_waiting_edit_is_allowed_or_denied_from_its_panel() {
    for set in [KeySet::Regular, KeySet::Vim, KeySet::Emacs] {
        for (key, allowed) in [('1', true), ('3', false)] {
            check_edit_choice(set, key, allowed).await;
        }
    }
}

async fn check_edit_choice(set: KeySet, key: char, allowed: bool) {
    let (_node, shell, mut app, intended, home, id, asking) = asked_to_edit(set).await;
    assert!(
        row_of(&app, "! edit  notes.txt").is_some_and(|at| {
            app.conversation_rows(120)[at]
                .0
                .ends_with("waiting for you")
        }),
        "{:#?}",
        app.conversation_rows(120)
    );
    app.focus = gents_shell::app::Pane::Panel;
    press(&mut app, '2');
    assert_eq!(
        app.notice.as_deref(),
        Some("each file change is approved on its own: allow it or deny it"),
        "{set:?}"
    );
    assert!(intended.try_recv().is_err(), "{set:?}");
    let pending = gents_session::plugin_approval::pending_requests(home.path()).unwrap();
    assert!(pending.iter().any(|request| request.id == id), "{set:?}");

    press(&mut app, key);
    let answered = intended.try_recv().expect("the answer");
    let Intent::Approve { item, .. } = &answered else {
        panic!("{answered:?}");
    };
    assert_eq!(*item, id);
    shell.intend(answered);
    assert_eq!(asking.await.unwrap(), allowed, "{set:?} {key}");
    shell.apply_through(&mut app, is_unasked).await;
    assert!(
        row_of(&app, "… edit  notes.txt").is_some(),
        "the call runs on until its own end is told"
    );
}

/// The queue takes the first answer, whichever client gives it.
#[nuclei::test]
async fn an_approval_another_client_answered_first_says_so_and_leaves() {
    let (_node, shell, mut app, _intended, home, id, asking) = asked_to_edit(KeySet::Vim).await;
    let deny = gents_session::plugin_approval::Answer::Deny;
    gents_session::plugin_approval::decide(home.path(), &id, deny).unwrap();
    assert!(!asking.await.unwrap(), "the first answer decides");
    shell.intend(Intent::Approve {
        item: id,
        choice: gents_shell::source::ApprovalChoice::Allow,
    });
    let said = "this approval no longer waits: it was answered elsewhere or timed out";
    let mut late = false;
    while !late || !app.tabs[0].prompts.is_empty() {
        let update = shell.next().await;
        late |= update == Update::Notice(said.to_string());
        app.apply(update);
    }
}

#[nuclei::test]
async fn d_shows_the_diff_of_the_waiting_edit() {
    let (_node, shell, mut app, intended, _home, id, _asking) = asked_to_edit(KeySet::Vim).await;
    app.focus = gents_shell::app::Pane::Panel;
    press(&mut app, 'd');
    let read = intended.try_iter().last();
    let asked = Intent::ReadApprovalDiff { item: id.clone() };
    assert_eq!(read, Some(asked.clone()));
    shell.intend(asked);
    let is_diff = |update: &Update| matches!(update, Update::ApprovalDiff { .. });
    let told = shell.apply_through(&mut app, is_diff).await;
    let diff = "@@ line 1\n     1 | one\n-    2 | two\n+    2 | 2\n     3 |";
    assert_eq!(
        told.last(),
        Some(&Update::ApprovalDiff {
            item: id,
            diff: Ok(diff.to_string()),
        })
    );
}

/// `/voice off` with no conversation running says so rather than starting one.
#[nuclei::test]
async fn voice_off_with_voice_off_says_it_is_already_off() {
    let node = ChatNode::with_agents(&["a"], &["a"]).await;
    let shell = open_shell(node.work());
    shell.intend(Intent::Voice {
        tab: 0,
        session: None,
        agent: did("a"),
        on: false,
    });
    let read = shell
        .until(|update| matches!(update, Update::Notice(notice) if notice.contains("voice")))
        .await;
    assert!(
        matches!(read.last(), Some(Update::Notice(notice)) if notice == "voice is already off"),
        "{read:?}"
    );
    assert!(
        !read
            .iter()
            .any(|update| matches!(update, Update::Voice(Some(_)))),
        "{read:?}"
    );
}

/// Ordering: closes the shell as `open` does, the source ending as the intents go, beside
/// `end_all`.
#[cfg(unix)]
async fn closing_sends_one_hang_up_then_kills(script: &str) {
    let node = ChatNode::new().await;
    for work in [Ok(node.work()), Err("jobs are off".to_string())] {
        let held = HeldPipe::new();
        let folder = tempfile::tempdir().unwrap();
        let groups = bang::Groups::default();
        let launch = Launch {
            tree: Some(folder.path().into()),
            groups: groups.clone(),
            ..Default::default()
        };
        let shell = open_shell_with(work, launch);
        shell.intend(Intent::RunShell {
            tab: 0,
            id: 1,
            command: format!("exec perl -e '{script}' '{}'", held.path.display()),
        });
        let held = held.forking().await;

        nuclei::join!(shell.close(), groups.end_all());

        let (signal, held) = held.line().await;
        assert_eq!(signal.as_deref(), Some("HUP"));
        held.gone().await;
    }
}

#[cfg(unix)]
#[nuclei::test]
async fn closing_the_shell_hangs_a_running_command_up_and_never_interrupts_it() {
    closing_sends_one_hang_up_then_kills(
        r#"
        open my $out, ">", shift or die;
        $SIG{INT} = $SIG{HUP} = sub { syswrite $out, "$_[0]\n" };
        syswrite $out, "$$\ngo\n";
        my $end = time + 1009;
        select(undef, undef, undef, 0.01) while time < $end;
    "#,
    )
    .await;
}

/// External premise: a shell's `&` job ignores the interrupt.
#[cfg(unix)]
#[nuclei::test]
async fn closing_the_shell_kills_a_job_that_outlives_its_leader_s_hang_up() {
    closing_sends_one_hang_up_then_kills(
        r#"
        open my $out, ">", shift or die;
        if (!fork) {
            $SIG{INT} = "IGNORE";
            $SIG{HUP} = sub { syswrite $out, "HUP\n" };
            syswrite $out, "$$\ngo\n";
            my $end = time + 1009;
            select(undef, undef, undef, 0.01) while time < $end;
            exit;
        }
        wait;
    "#,
    )
    .await;
}

#[cfg(unix)]
#[nuclei::test]
async fn a_node_switch_stops_a_running_command_on_a_node_and_on_a_lost_one() {
    let node = ChatNode::new().await;
    for work in [Ok(node.work()), Err("jobs are off".to_string())] {
        let held = HeldPipe::new();
        let folder = tempfile::tempdir().unwrap();
        let groups = bang::Groups::default();
        let launch = Launch {
            tree: Some(folder.path().into()),
            groups: groups.clone(),
            ..Default::default()
        };
        let shell = open_shell_with(work, launch);
        shell.intend(Intent::RunShell {
            tab: 0,
            id: 1,
            command: format!(
                "exec perl -e '{TELLS_ITS_SIGNAL}' '{}'",
                held.path.display()
            ),
        });
        let held = held.forking().await;

        let other = gents_shell::source::NodeRef {
            did: "did:key:studio".to_string(),
            name: "studio".to_string(),
            local: true,
        };
        shell.intend(Intent::Act {
            menu: MenuId::Nodes,
            act: MenuAct::Node(gents_shell::source::NodeAct::Use {
                node: other.clone(),
                confirmed: true,
            }),
        });
        let ceiling = gents_store::test_support::STALL_CEILING;
        let switched = nuclei::time::timeout(ceiling, shell.source).await;
        if switched.is_err() {
            groups.end_all().await;
        }
        assert_eq!(switched.ok(), Some(Some(other)), "the switch stops it");

        let (signal, held) = held.line().await;
        assert_eq!(signal.as_deref(), Some("INT"));
        held.gone().await;
    }
}
