use gents_store::node_scope::ContextCalls as _;
mod agent_home;
mod claimed_request;
#[cfg(test)]
pub(crate) mod doubles;
pub mod lineage_fixtures;
mod mixed_signing_store;

pub use agent_home::AgentHome;
pub use claimed_request::{ClaimedRequest, ClaimedRequestBuilder, Stage};
pub use mixed_signing_store::MixedSigningStore;

/// An explicitly empty set of lifecycle plugins, for a test below the bundled
/// plugins whose code reaches no lifecycle point. A test that reaches one
/// runs core alone, which no production node does.
pub fn no_lifecycle_plugins() -> gents_store::node_extension::Extensions {
    gents_store::node_extension::Extensions::of(std::sync::Arc::new(
        crate::request::hooks::registry::Registry::default(),
    ))
}

use crate::request::watcher::DefraWatcher;

pub struct ScopedWatcherFixture {
    pub node: Arc<defra_node::Node>,
    pub node_did: String,
    pub agent: Arc<dyn gents_store::identity::NodeIdentity>,
    pub access: gents_store::config_client::ConfigAccess,
    pub client_access: gents_store::config_client::ConfigAccess,
    /// Every provisioned Agent in Agent-DID order, the order
    /// `Watcher::set_agent_identities` holds. `agent` and `access` are its
    /// first element.
    pub agents: Vec<Arc<dyn gents_store::identity::NodeIdentity>>,
    pub accesses: Vec<gents_store::config_client::ConfigAccess>,
    pub _home: gents_store::test_support::TestStore,
}

impl ScopedWatcherFixture {
    pub async fn new() -> Self {
        Self::with_agent_count(1).await
    }

    /// A home serving `count` enabled managed Agents, each with its own
    /// resolved signing identity, so one scan fans out over several actors.
    pub async fn with_agent_count(count: usize) -> Self {
        use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
        use gents_store::identity::NodeIdentity;

        assert!(count > 0, "a watcher fixture serves at least one agent");
        let db = gents_store::test_support::TestStore::start(
            "scoped-watcher",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let (home, user, client_access) =
            gents_documents::test_support::SignedHome::enroll(db, "scoped-watcher-user")
                .await
                .into_parts();
        let node = home.node.clone();
        let runtime = home.node_identity.clone();
        let mut bindings = Vec::with_capacity(count);
        for _ in 0..count {
            bindings.push(
                gents_store::identity::provision_agent_identity_authorized(
                    &node,
                    runtime.as_ref(),
                    &identity::Did::new(user.did()).unwrap(),
                )
                .await
                .unwrap(),
            );
        }
        let profile_id = format!("{}:inference", bindings[0].agent_did);
        let backend_id = format!("{}:backend", bindings[0].agent_did);
        let mut documents = vec![
            (
                gents_store::collection::Collection::InferenceBackend,
                serde_json::json!({
                    "node_did": runtime.did(),
                    "backend_id": backend_id,
                    "name": "Scoped watcher inference",
                    "provider_kind": "OpenAiCompatible",
                    "endpoint": "http://127.0.0.1:1/v1",
                    "auth": {"kind": "unauthenticated"},
                }),
            ),
            (
                gents_store::collection::Collection::InferenceProfile,
                serde_json::json!({
                    "node_did": runtime.did(),
                    "profile_id": profile_id,
                    "backend_id": backend_id,
                    "model_name": "test-model",
                }),
            ),
        ];
        for binding in &bindings {
            documents.push((
                gents_store::collection::Collection::Agent,
                serde_json::json!({
                    "node_did": runtime.did(),
                    "agent_did": binding.agent_did,
                    "creation_nonce": binding.creation_nonce,
                    "display_name": "Scoped watcher agent",
                    "inference_profile_id": profile_id,
                    "enabled": true,
                }),
            ));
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
        client_access
            .transact_write("test.scoped_watcher.agent", |txn| {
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
        // Production projects the AgentBaseline from each live Agent document
        // (tool permission projection); this fixture has no projection pass, so
        // it grants the same set as the node admin, as the other Agent fixtures do.
        let admin = gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(runtime.did()).unwrap(),
        );
        let mut agents = Vec::with_capacity(count);
        for binding in &bindings {
            gents_store::identity::GrantSet::AgentBaseline
                .grant(&admin, &identity::Did::new(&binding.agent_did).unwrap())
                .await
                .unwrap();
            agents.push(
                gents_store::identity::resolve_agent_identity(runtime.as_ref(), binding).unwrap(),
            );
        }
        // `Watcher::set_agent_identities` sorts by DID; the fixture exposes the
        // same order so one index names one Agent under both.
        agents.sort_by(|a, b| a.did().cmp(b.did()));
        let accesses = agents
            .iter()
            .map(|agent| {
                gents_store::config_client::ConfigAccess::local_managed_agent(
                    node.clone(),
                    agent.did().parse().unwrap(),
                    agent.as_ref(),
                )
                .unwrap()
            })
            .collect::<Vec<_>>();
        let agent = agents[0].clone();
        let access = accesses[0].clone();
        Self {
            node,
            node_did: runtime.did().to_owned(),
            agent,
            access,
            client_access,
            agents,
            accesses,
            _home: home,
        }
    }

    pub fn watcher(&self) -> DefraWatcher {
        DefraWatcher::for_agents(self.node.clone(), &self.node_did, vec![self.agent.clone()])
            .expect("selected-agent request watcher")
    }

    /// A watcher holding every provisioned Agent, as a node with several
    /// enabled Agents builds one.
    pub fn watcher_for_all(&self) -> DefraWatcher {
        DefraWatcher::for_agents(self.node.clone(), &self.node_did, self.agents.clone())
            .expect("multi-agent request watcher")
    }

    /// Creates the request as its requesting User through the signed client
    /// path, then grants the selected Agent `working_agent`. An Agent holds
    /// no create right on `delivered_requests`, so it cannot create its own rows.
    pub async fn create_request(&self, input: serde_json::Value) -> String {
        self.create_request_for(&self.agent, input).await
    }

    /// [`Self::create_request`] selecting the Agent at `index` in
    /// [`Self::agents`].
    pub async fn create_request_for_index(
        &self,
        index: usize,
        mut input: serde_json::Value,
    ) -> String {
        input["agent_did"] = serde_json::json!(self.agents[index].did());
        self.create_request_for(&self.agents[index], input).await
    }

    async fn create_request_for(
        &self,
        selected: &Arc<dyn gents_store::identity::NodeIdentity>,
        input: serde_json::Value,
    ) -> String {
        let agent = identity::Did::new(selected.did()).unwrap();
        self.client_access
            .transact_write("test.watcher.request", |txn| {
                let input = &input;
                let agent = &agent;
                Box::pin(async move {
                    let session_created = if let (Some(node_did), Some(session_id)) =
                        (input["node_did"].as_str(), input["session_id"].as_str())
                    {
                        crate::session::ensure_session_in_txn(
                            txn,
                            crate::session::NewAgentSession {
                                session_id,
                                node_did,
                                agent_did: agent.as_str(),
                                requester_did: input["requester_did"].as_str(),
                                title: None,
                                provenance: None,
                                created_at: "2026-01-01T00:00:00Z",
                            },
                        )
                        .await?
                    } else {
                        false
                    };
                    let created = txn
                        .execute_client_signed_create(
                            "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                            &serde_json::json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentRequest", serde_json::json!(input)).await}),
                            gents_protocol::schemas::AGENT_REQUEST,
                        )
                        .await?;
                    let doc_id = gents_store::graphql::created_doc_id(&created, "AgentRequest")?;
                    txn.add_actor_relationship("AgentRequest", &doc_id, "working_agent", agent)
                        .await?;
                    if session_created {
                        if let (Some(node_did), Some(session_id)) =
                            (input["node_did"].as_str(), input["session_id"].as_str())
                        {
                            grant_session_worker_in_txn(txn, node_did, session_id, agent).await?;
                        }
                    }
                    Ok::<_, anyhow::Error>(doc_id)
                })
            })
            .await
            .expect("create watcher request for selected agent")
    }

    pub fn request_input(&self, request_id: &str, session_id: &str) -> serde_json::Value {
        serde_json::json!({
            "request_id": request_id,
            "purpose": "normal",
            "node_did": self.node_did,
            "agent_did": self.agent.did(),
            "session_id": session_id,
            "content": "test",
            "lifecycle_state": "pending",
            "execution_origin": "interactive",
            "created_at": "2026-03-12T00:00:01Z",
            "retry_count": 0,
        })
    }

    pub async fn insert_request(
        &self,
        request_id: &str,
        session_id: &str,
        lifecycle_state: &str,
        created_at: &str,
    ) -> String {
        let mut input = self.request_input(request_id, session_id);
        input["lifecycle_state"] = serde_json::json!(lifecycle_state);
        input["created_at"] = serde_json::json!(created_at);
        self.create_request(input).await
    }

    /// [`Self::insert_request`] selecting the Agent at `index` in [`Self::agents`].
    pub async fn insert_request_for_index(
        &self,
        index: usize,
        request_id: &str,
        session_id: &str,
        lifecycle_state: &str,
        created_at: &str,
    ) -> String {
        let mut input = self.request_input(request_id, session_id);
        input["agent_did"] = serde_json::json!(self.agents[index].did());
        input["lifecycle_state"] = serde_json::json!(lifecycle_state);
        input["created_at"] = serde_json::json!(created_at);
        self.create_request_for(&self.agents[index], input).await
    }

    pub async fn insert_incoherent_request(&self, request_id: &str, session_id: &str) -> String {
        let mut input = self.request_input(request_id, session_id);
        input["request_hop"] = serde_json::json!(1);
        input["caused_by_parent_request_id"] = serde_json::json!("parent-req-exists");
        self.create_request(input).await
    }

    pub async fn update_request(&self, doc_id: &str, input: serde_json::Value) {
        let doc = gents_store::graphql::escape_graphql_string(doc_id);
        let input = gents_protocol::graphql::graphql_input_literal(&input).unwrap();
        self.access
            .write(
                "test.watcher.update",
                &format!(
                    r#"mutation {{ update_AgentRequest(docID: "{doc}", input: {input}) {{ _docID }} }}"#
                ),
            )
            .await
            .expect("update watcher request as selected agent");
    }

    pub async fn set_completed(&self, doc_id: &str) {
        self.update_request(
            doc_id,
            serde_json::json!({ "lifecycle_state": "completed" }),
        )
        .await;
    }

    pub async fn request_row(&self, doc_id: &str) -> serde_json::Value {
        self.request_row_for_index(0, doc_id).await
    }

    /// [`Self::request_row`] reading through the Agent at `index` in
    /// [`Self::agents`], which is the only identity that may see that Agent's rows.
    pub async fn request_row_for_index(&self, index: usize, doc_id: &str) -> serde_json::Value {
        let doc = gents_store::graphql::escape_graphql_string(doc_id);
        let response = self.accesses[index].execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}, limit: 2) {{ lifecycle_state failure_reason claimed_at terminalized_at terminal_redrive_attempts }} }}"#
        )).await.unwrap();
        let rows = response["data"]["AgentRequest"]
            .as_array()
            .unwrap_or_else(|| panic!("selected agent must read request: {response}"));
        let [row] = rows.as_slice() else {
            panic!("the selected agent must see exactly one request: {response}");
        };
        row.clone()
    }
}

use crate::session::{output, SequencedMessage};
use gents_protocol::message::Message;

use crate::request::lifecycle::RequestLifecycle;
use crate::request::streaming::DefraStreamWriter;
use defra_node::Node as EmbeddedNode;
use std::sync::Arc;

pub struct FixtureGuard {
    pub _db: gents_store::test_support::TestStore,
    pub owner: gents_store::config_client::ConfigAccess,
}

pub fn fixture_access(
    node: &Arc<EmbeddedNode>,
    lifecycle: &RequestLifecycle,
) -> gents_store::config_client::ConfigAccess {
    gents_store::config_client::ConfigAccess::local_with_agent_signer(
        node.clone(),
        lifecycle.actor_did().unwrap(),
        lifecycle.managed_agent_signer().unwrap(),
    )
    .unwrap()
}

pub async fn fixture_with_ids(
    name: &str,
    request_id: &str,
    session_id: &str,
) -> (
    Arc<EmbeddedNode>,
    FixtureGuard,
    RequestLifecycle,
    DefraStreamWriter,
) {
    let home = gents_documents::test_support::SignedHome::start(
        name,
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&home).await;
    let claimed = ClaimedRequest::client_signed(&home, &binding)
        .ids(request_id, session_id)
        .drive(Stage::Executing)
        .await;
    let writer = claimed.writer.expect("an executing request has its writer");
    let (db, _user, owner) = home.into_parts();
    (
        db.node.clone(),
        FixtureGuard { _db: db, owner },
        claimed.lifecycle,
        writer,
    )
}

pub async fn fixture_query(
    access: &gents_store::config_client::ConfigAccess,
    document: &str,
) -> defra_node::QueryResponse {
    access
        .transact_readonly("test.canonical_stream.read", |txn| {
            Box::pin(async move { txn.execute_local_response(document).await })
        })
        .await
        .unwrap()
}

pub async fn fixture(
    name: &str,
) -> (
    Arc<EmbeddedNode>,
    FixtureGuard,
    RequestLifecycle,
    DefraStreamWriter,
) {
    fixture_with_ids(name, &format!("request-{name}"), &format!("session-{name}")).await
}

use gents_store::config_client::ConfigAccess;
use gents_store::identity::KeyIdentity;

pub async fn publish_provider_message(
    writer: &crate::request::streaming::DefraStreamWriter,
    request: &crate::request::lifecycle::RequestLifecycle,
    turn: usize,
    message: &gents_protocol::message::Message,
) -> anyhow::Result<String> {
    writer
        .start_provider_attempt(
            &request.request().doc_id,
            turn,
            0,
            format!("inference.{}", turn + 1).parse()?,
        )
        .await;
    Ok(writer
        .publish_native_turn(request, turn, 0, message)
        .await?
        .message_doc_id)
}

pub async fn admitted_client_lifecycle(
    node: std::sync::Arc<defra_node::Node>,
    runtime: std::sync::Arc<dyn gents_store::identity::NodeIdentity>,
    request: &gents_protocol::row::AgentRequest,
    agent: &dyn gents_store::identity::NodeIdentity,
) -> anyhow::Result<crate::request::lifecycle::RequestLifecycle> {
    ClaimedRequest::admit_request(
        node,
        runtime,
        request,
        agent,
        60,
        crate::request::lifecycle::ExecutionOrigin::Interactive,
        "",
    )
    .await
}

/// Create an Agent-owned session as that Agent and publish its Agent
/// relationships in the same transaction, so requests and Goals may bind it.
pub async fn create_agent_owned_session(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> String {
    create_agent_owned_session_at(
        access,
        node_did,
        session_id,
        requester_did,
        "2020-01-01T00:00:00Z",
    )
    .await
}

/// `created_at` is immutable on AgentSession, so a fixture that needs a
/// particular creation time supplies it here rather than updating the row.
pub async fn create_agent_owned_session_at(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    created_at: &str,
) -> String {
    access
        .transact_write("test.agent_owned_session", |txn| {
            Box::pin(stage_agent_owned_session_in_txn(
                txn,
                node_did,
                session_id,
                requester_did,
                created_at,
            ))
        })
        .await
        .unwrap()
}

pub async fn stage_agent_owned_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    created_at: &str,
) -> anyhow::Result<String> {
    let agent_did = txn
        .actor_did()
        .ok_or_else(|| anyhow::anyhow!("session fixture requires its Agent"))?;
    let created = crate::session::ensure_session_in_txn(
        txn,
        crate::session::NewAgentSession {
            session_id,
            node_did,
            agent_did,
            requester_did,
            title: None,
            provenance: None,
            created_at,
        },
    )
    .await?;
    let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn, node_did, session_id,
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("created session is not visible"))?;
    if created {
        let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
            txn,
            gents_store::collection::Collection::Agent,
            node_did,
            agent_did,
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("session Agent is not visible"))?;
        crate::session::stage_created_session_relationships_in_txn(
            txn,
            &session.doc_id,
            &agent_doc,
            &identity::Did::new(agent_did)?,
        )
        .await?;
    }
    Ok(session.doc_id)
}

/// Makes `agent` the working Agent of the session its fixture created, as the
/// session owner does for the Agent a session names.
pub async fn grant_session_worker_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    session_id: &str,
    agent: &identity::Did,
) -> anyhow::Result<()> {
    let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn, node_did, session_id,
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("fixture session is not visible to its creator"))?;
    txn.add_actor_relationship("AgentSession", &session.doc_id, "working_agent", agent)
        .await?;
    Ok(())
}

/// Creates `row` as `author`, filed under `session_id`, a session the author
/// owns, whatever session the row names, and lets `reader` read it as that
/// session's worker. Returns the row's document.
pub async fn file_row(
    author: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    reader: &str,
    (collection, schema): (&str, &str),
    mut row: serde_json::Value,
) -> String {
    let mut filed = row.clone();
    filed["session_id"] = session_id.into();
    filed["node_did"] = node_did.into();
    if filed["agent_did"].is_null() {
        filed["agent_did"] = reader.into();
    }
    let filed = gents_store::test_support::filed_input_as(author, collection, filed).await;
    row["_filed_underID"] = filed["_filed_underID"].clone();
    let doc = author
        .transact_write("test.file_row", |txn| {
            let row = &row;
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        &format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"),
                        &serde_json::json!({ "input": row }),
                        schema,
                    )
                    .await?;
                Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(&created, collection)?)
            })
        })
        .await
        .expect("the author files its own row");
    author
        .transact_write("test.file_row_reader", |txn| {
            Box::pin(async move {
                grant_session_worker_in_txn(txn, node_did, session_id, &reader.parse()?).await
            })
        })
        .await
        .expect("the author lets the reader read its session");
    doc
}

/// Makes the session owners' warnings visible to a scoped subscriber: tracing
/// caches callsite interest globally, so a scoped subscriber sees an event only
/// when a global default has enabled its target first.
pub fn enable_scoped_event_capture() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        tracing::subscriber::set_global_default(CapturedTargetSubscriber)
            .expect("no other global tracing default in this test binary");
    });
}

struct CapturedTargetSubscriber;

impl tracing::Subscriber for CapturedTargetSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("gents_session::")
            || metadata.target() == crate::session::REFUSAL_PROJECTION_EVENT_TARGET
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::Id {
        tracing::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::Id, _follows: &tracing::Id) {}

    fn event(&self, _event: &tracing::Event<'_>) {}

    fn enter(&self, _span: &tracing::Id) {}

    fn exit(&self, _span: &tracing::Id) {}
}

/// The Agent `agent_did` with every field an Agent row requires, created by
/// the caller `access` acts for when the home holds none.
pub async fn ensure_fixture_agent(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> String {
    access
        .transact_write("test.fixture_agent", |txn| {
            Box::pin(async move {
                let held = txn
                    .execute(&format!(
                        r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                        gents_store::graphql::escape_graphql_string(agent_did)
                    ))
                    .await?;
                if let Some(doc_id) = held["data"]["Agent"][0]["_docID"].as_str() {
                    return Ok::<_, anyhow::Error>(doc_id.to_owned());
                }
                let created = txn
                    .execute_client_signed_create(
                        "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                        &serde_json::json!({"input": {
                            "node_did": node_did, "agent_did": agent_did,
                            "creation_nonce": agent_did, "inference_profile_id": "fixture",
                        }}),
                        gents_protocol::schemas::AGENT,
                    )
                    .await?;
                Ok(gents_store::graphql::created_doc_id(&created, "Agent")?)
            })
        })
        .await
        .unwrap()
}

pub async fn seed_owned_agent(
    access: &ConfigAccess,
    runtime_did: &str,
    agent: &gents_protocol::agent_identity::AgentIdentityBinding,
) {
    access.transact_write("test.client.owned_agent", |txn| Box::pin(async move {
        let node = txn.execute_client_signed_create(
            "mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
            &serde_json::json!({"input":{"node_did":runtime_did}}),
            gents_protocol::schemas::NODE,
        ).await?;
        let node = gents_store::graphql::created_doc_id(&node, "Node")?;
        let created = txn.execute_client_signed_create(
            "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
            &serde_json::json!({"input":{"node_did":runtime_did,"agent_did":agent.agent_did,"creation_nonce":agent.creation_nonce,"inference_profile_id":"fixture","enabled":true}}),
            gents_protocol::schemas::AGENT,
        ).await?;
        let agent_doc = gents_store::graphql::created_doc_id(&created, "Agent")?;
        txn.add_actor_relationship("Node", &node, "runtime_reader", &identity::Did::new(runtime_did)?).await?;
        txn.add_resource_relationship("Agent", &agent_doc, "parent", "nodes", &node).await?;
        txn.add_actor_relationship("Agent", &agent_doc, "executor", &identity::Did::new(&agent.agent_did)?).await?;
        Ok::<_, anyhow::Error>(())
    })).await.unwrap();
}

/// A node served over HTTP through the protected start, with the runtime
/// identity it runs as.
pub async fn serve_client_node(
    name: &str,
    composition: gents_store::node_extension::Extensions,
) -> (gents_store::test_support::TestStore, KeyIdentity) {
    let db = gents_store::test_support::TestStore::start(name, composition).await;
    let runtime = gents_store::test_support::held_runtime_identity(db.node_identity.did());
    (db, runtime)
}

pub async fn sequenced_history_on(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    node_did: &str,
    requester: Option<&str>,
    after: Option<u32>,
    excluded_request: Option<&str>,
) -> anyhow::Result<Vec<SequencedMessage>> {
    output::sequenced::load_sequenced_messages_using(
        output::access::ReadAccess::Config(access),
        session_id,
        node_did,
        requester,
        output::sequenced::SequencedMessageFilter {
            after_sequence: after,
            exclude_request_doc_id: excluded_request,
            ..Default::default()
        },
    )
    .await
}

pub async fn history_on(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    node_did: &str,
    requester: Option<&str>,
    excluded_request: Option<&str>,
) -> anyhow::Result<Vec<Message>> {
    Ok(sequenced_history_on(
        access,
        session_id,
        node_did,
        requester,
        None,
        excluded_request,
    )
    .await?
    .into_iter()
    .map(|row| row.message)
    .collect())
}

pub async fn session_rewrite_rows(
    access: &gents_store::config_client::ConfigAccess,
) -> Vec<Vec<String>> {
    let response = access
        .execute(
            "{ AgentSession { _docID session_id agent_did } \
           AgentMessage { _docID session_id sequence message_key } \
           CompactionEntry { _docID session_id sequence compaction_key summary } \
           Attachment { _docID session_doc_id digest } }",
        )
        .await
        .unwrap();
    let data = &response["data"];
    [
        "AgentSession",
        "AgentMessage",
        "CompactionEntry",
        "Attachment",
    ]
    .into_iter()
    .map(|collection| {
        let mut rows = data[collection]
            .as_array()
            .expect("collection rows")
            .iter()
            .map(|row| row.to_string())
            .collect::<Vec<_>>();
        rows.sort();
        rows
    })
    .collect()
}

/// Stores `files` in the session as the send that names them does.
pub async fn store_files(
    access: &gents_store::config_client::ConfigAccess,
    session_doc_id: &str,
    files: &[gents_protocol::request_input::AttachmentFile],
) {
    let references = files
        .iter()
        .map(|file| file.reference().clone())
        .collect::<Vec<_>>();
    stage_files(access, session_doc_id, &references, files)
        .await
        .unwrap();
}

/// [`store_files`] for a send that names `references` and brings `files`.
pub(crate) async fn stage_files(
    access: &gents_store::config_client::ConfigAccess,
    session_doc_id: &str,
    references: &[gents_protocol::request_input::AttachmentReference],
    files: &[gents_protocol::request_input::AttachmentFile],
) -> anyhow::Result<()> {
    access
        .transact_signed_conflict_rebuild(STAGE_FILES, |txn| {
            Box::pin(async move {
                Ok(crate::session::attachments::stage_attachments_in_txn(
                    txn,
                    session_doc_id,
                    references,
                    files,
                )
                .await?)
            })
        })
        .await
}

pub(crate) const STAGE_FILES: &str = "test.stage_files";

/// The shared fixture installs its Agent as the non-admin user, which the
/// native source projection refuses; this fixture installs it as the node.
pub async fn fork_reader_node(
    name: &str,
) -> (
    gents_store::test_support::TestStore,
    gents_store::identity::KeyIdentity,
    gents_store::config_client::ConfigAccess,
    gents_protocol::agent_identity::AgentIdentityBinding,
) {
    use gents_store::config_client::NodePermission;
    use gents_store::identity::NodeIdentity;
    let (db, user, client) = gents_documents::test_support::SignedHome::start(
        name,
        crate::test_support::no_lifecycle_plugins(),
    )
    .await
    .into_parts();
    let runtime = db.node_identity.as_ref();
    let admin = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(runtime.did()).unwrap(),
    );
    let user_did = identity::Did::new(user.did()).unwrap();
    admin
        .grant_node_permission(&user_did, NodePermission::DacRelationDelete)
        .await
        .unwrap();
    let binding =
        gents_store::identity::provision_agent_identity_authorized(&db.node, runtime, &user_did)
            .await
            .unwrap();
    gents_inference::test_support::install_test_agent_binding_with_access(
        runtime.did(),
        "Default fixture agent",
        &binding,
        &client,
    )
    .await;
    gents_documents::test_support::set_test_default_agent_as(
        &client,
        runtime.did(),
        &binding.agent_did,
    )
    .await;
    (db, user, client, binding)
}

pub async fn assert_block_signer(node: &defra_node::Node, cid: &str, signer: &str) {
    let (block, signature) = node
        .authorized_signed_block_bytes_by(cid, signer)
        .await
        .unwrap();
    let block = defra_core::block::Block::from_dag_cbor(&block).unwrap();
    let signature = defra_core::block::Signature::from_dag_cbor(&signature).unwrap();
    assert_eq!(
        db::block::verify::verified_signature_signer_did(&block, &signature).unwrap(),
        signer
    );
}

pub async fn test_p2p_home(name: &str) -> gents_documents::test_support::SignedHome {
    let db = gents_store::test_support::TestStore::start_configured(
        name,
        crate::test_support::no_lifecycle_plugins(),
        std::sync::Arc::new(|home, builder| {
            builder.with_pinc(gents_store::test_support::transport::test_p2p_config(
                &Default::default(),
                &home.join("data"),
            ))
        }),
    )
    .await;
    gents_documents::test_support::SignedHome::enroll(db, name).await
}

pub async fn test_p2p_db(name: &str) -> gents_store::test_support::TestStore {
    test_p2p_home(name).await.into_parts().0
}

/// Interrupts the request `request_doc_id` through the production owner, as
/// `access`: a running request by its session's interrupt marker, a pending
/// one before its claim.
pub async fn interrupt_request_doc(
    access: &gents_store::config_client::ConfigAccess,
    request_doc_id: &str,
) -> crate::request::interrupt::RequestInterrupt {
    let row = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ node_did requester_did }} }}"#,
            gents_store::graphql::escape_graphql_string(request_doc_id)
        ))
        .await
        .unwrap()["data"]["AgentRequest"][0]
        .clone();
    crate::request::interrupt::interrupt_request_by_doc_id_with_access(
        access,
        request_doc_id,
        row["node_did"].as_str().unwrap(),
        row["requester_did"].as_str(),
    )
    .await
    .unwrap()
}

/// Interrupts the session of the request `request_doc_id` at `at` for a
/// fixture that wrote the request itself: the request records the marker's
/// generation as a claim would, and the marker is bumped as the interrupt
/// owner bumps it. A session the fixture created without its marker gets one.
pub async fn interrupt_session_of_request_at(
    node: &std::sync::Arc<defra_node::Node>,
    request_doc_id: &str,
    at: &str,
) {
    let root = node
        .node_identity_did()
        .map(|did| identity::Did::new(did).expect("node DID"))
        .expect("fixture node identity");
    interrupt_session_of_request_as(
        &gents_store::config_client::ConfigAccess::local_as(node.clone(), root),
        request_doc_id,
        at,
    )
    .await;
}

/// [`interrupt_session_of_request_at`] as the actor of `access`, which must
/// read the request and its session and update the session's marker.
pub async fn interrupt_session_of_request_as(
    access: &gents_store::config_client::ConfigAccess,
    request_doc_id: &str,
    at: &str,
) {
    let doc = gents_store::graphql::escape_graphql_string(request_doc_id);
    access.transact_write(
        "test.interrupt_session_of_request",
        |txn| {
            let doc = &doc;
            Box::pin(async move {
                let row = txn
                    .execute(&format!(
                        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ node_did session_id interrupt_generation }} }}"#
                    ))
                    .await?["data"]["AgentRequest"][0]
                    .clone();
                let (node_did, session_id) = (
                    row["node_did"].as_str().unwrap_or_default(),
                    row["session_id"].as_str().unwrap_or_default(),
                );
                let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                    txn, node_did, session_id,
                )
                .await?
                .ok_or_else(|| anyhow::anyhow!("fixture request has no session"))?;
                let marker = match crate::session::interrupt_marker::read_in_txn(txn, &session.doc_id).await? {
                    Some(marker) => marker,
                    None => {
                        crate::session::interrupt_marker::create_in_txn(txn, &session.doc_id, node_did, session_id)
                            .await?;
                        crate::session::interrupt_marker::read_in_txn(txn, &session.doc_id)
                            .await?
                            .ok_or_else(|| anyhow::anyhow!("fixture marker disappeared"))?
                    }
                };
                if row["interrupt_generation"].is_null() {
                    txn.execute(&format!(
                        r#"mutation {{ update_AgentRequest(docID: "{doc}", input: {{ interrupt_generation: {} }}) {{ _docID }} }}"#,
                        marker.generation
                    ))
                    .await?;
                }
                crate::session::interrupt_marker::bump_in_txn(txn, &marker, at)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("fixture marker bump wrote nothing"))?;
                Ok::<_, anyhow::Error>(())
            })
        },
    )
    .await
    .unwrap();
}

/// Records on a request the fixture wrote as running the generation of its
/// session's marker, as its claim would.
pub async fn record_claim_generation(
    node: &std::sync::Arc<defra_node::Node>,
    request_doc_id: &str,
) {
    let doc = gents_store::graphql::escape_graphql_string(request_doc_id);
    let root = node
        .node_identity_did()
        .map(|did| identity::Did::new(did).unwrap());
    gents_store::config_client::ConfigAccess::transact_local_write(
        node,
        root,
        "test.record_claim_generation",
        |txn| {
            let doc = &doc;
            Box::pin(async move {
                let row = txn
                    .execute(&format!(
                        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ node_did session_id }} }}"#
                    ))
                    .await?["data"]["AgentRequest"][0]
                    .clone();
                let marker = crate::session::interrupt_marker::read_for_session_in_txn(
                    txn,
                    row["node_did"].as_str().unwrap_or_default(),
                    row["session_id"].as_str().unwrap_or_default(),
                )
                .await?
                .ok_or_else(|| anyhow::anyhow!("fixture request's session has no marker"))?;
                txn.execute(&format!(
                    r#"mutation {{ update_AgentRequest(docID: "{doc}", input: {{ interrupt_generation: {} }}) {{ _docID }} }}"#,
                    marker.generation
                ))
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        },
    )
    .await
    .unwrap();
}

/// For a request a fixture wrote as running, as the actor of `access`:
/// creates its session with the session's marker when the fixture wrote
/// none, and records the marker's generation on the request, as its claim
/// would have.
pub async fn record_running_request_as(
    access: &gents_store::config_client::ConfigAccess,
    request_doc_id: &str,
) {
    let doc = gents_store::graphql::escape_graphql_string(request_doc_id);
    access
        .transact_write("test.record_running_request", |txn| {
            let doc = &doc;
            Box::pin(async move {
                let row = txn
                    .execute(&format!(
                        r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}) {{ node_did session_id requester_did agent_did created_at }} }}"#
                    ))
                    .await?["data"]["AgentRequest"][0]
                    .clone();
                let (node_did, session_id) = (
                    row["node_did"].as_str().unwrap_or_default(),
                    row["session_id"].as_str().unwrap_or_default(),
                );
                let session_doc = match gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                    txn, node_did, session_id,
                )
                .await?
                {
                    Some(session) => session.doc_id,
                    None => {
                        let created = txn
                            .execute_with_variables(
                                "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                                &serde_json::json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentSession", serde_json::json!({
                                    "node_did": node_did, "session_id": session_id,
                                    "requester_did": row["requester_did"], "agent_did": row["agent_did"],
                                    "created_at": row["created_at"],
                                })).await}),
                            )
                            .await?;
                        gents_store::graphql::created_doc_id(&created, "AgentSession")?
                    }
                };
                let marker = match crate::session::interrupt_marker::read_in_txn(txn, &session_doc).await? {
                    Some(marker) => marker,
                    None => {
                        crate::session::interrupt_marker::create_in_txn(txn, &session_doc, node_did, session_id)
                            .await?;
                        crate::session::interrupt_marker::read_in_txn(txn, &session_doc)
                            .await?
                            .ok_or_else(|| anyhow::anyhow!("fixture marker disappeared"))?
                    }
                };
                txn.execute(&format!(
                    r#"mutation {{ update_AgentRequest(docID: "{doc}", input: {{ interrupt_generation: {} }}) {{ _docID }} }}"#,
                    marker.generation
                ))
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

pub async fn pending_client_fixture_request(
    node: &std::sync::Arc<defra_node::Node>,
    client: &gents_store::config_client::ConfigAccess,
    runtime: std::sync::Arc<dyn gents_store::identity::NodeIdentity>,
    requester: &dyn gents_store::identity::NodeIdentity,
    agent: &dyn gents_store::identity::NodeIdentity,
    mut create: gents_protocol::request_admission::AgentRequestCreate,
) -> anyhow::Result<crate::request::lifecycle::RequestLifecycle> {
    anyhow::ensure!(client.actor_did().as_deref() == Some(requester.did()));
    anyhow::ensure!(create.requester_did == requester.did() && create.agent_did == agent.did());
    create.session_doc_id =
        Some(crate::request::lifecycle::reserve_goal_session(client, &create).await?);
    let did = gents_store::graphql::escape_graphql_string(agent.did());
    let response = client
        .execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{did}" }} }}) {{ _docID }} }}"#
        ))
        .await?;
    let [row] = response["data"]["Agent"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing Agent rows"))?
        .as_slice()
    else {
        anyhow::bail!("client must see exactly one selected Agent");
    };
    create.agent_doc_id = Some(
        row["_docID"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Agent has no ID"))?
            .to_owned(),
    );
    crate::request::admission::sign_agent_request_create(requester, &mut create).await?;
    crate::request::lifecycle::submit_client_request(client, &create).await?;
    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(agent.did())?,
        agent,
    )?;
    let request_id = gents_store::graphql::escape_graphql_string(&create.request_id);
    let response = agent_access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{request_id}" }} }}) {{ {} }} }}"#,
            gents_protocol::row::AGENT_REQUEST_FIELDS
        ))
        .await?;
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(response["data"]["AgentRequest"][0].clone())?;
    let request = row.try_into()?;
    let authority = gents_store::test_support::no_enrollment_authority();
    let verifier = crate::request::admission::AgentRequestAdmissionVerifier::new(
        node.clone(),
        runtime.clone(),
        authority,
    );
    let (request, admission) = verifier
        .verify_fresh_for_claim_with_identity(&request, agent)
        .await?;
    anyhow::ensure!(
        admission.is_some(),
        "fixture client request lacks native claim admission"
    );
    let mut lifecycle = crate::request::lifecycle::RequestLifecycle::new_with_node_did(
        node.clone(),
        request,
        gents_store::test_support::UNREACHED_DEADLINE.as_secs(),
    );
    lifecycle.bind_managed_agent(agent)?;
    lifecycle.set_client_claim_admission(admission);
    Ok(lifecycle)
}

pub struct MeasuredRead<'a> {
    access: &'a gents_store::config_client::ConfigAccess,
    pub queries: std::sync::atomic::AtomicUsize,
    pub max_bytes: std::sync::atomic::AtomicUsize,
    pub total_bytes: std::sync::atomic::AtomicUsize,
}

impl<'a> MeasuredRead<'a> {
    pub fn new(access: &'a gents_store::config_client::ConfigAccess) -> Self {
        Self {
            access,
            queries: std::sync::atomic::AtomicUsize::new(0),
            max_bytes: std::sync::atomic::AtomicUsize::new(0),
            total_bytes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn record_input(&self, bytes: usize) {
        self.queries
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.max_bytes
            .fetch_max(bytes, std::sync::atomic::Ordering::Relaxed);
        self.total_bytes
            .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "queries": self.queries.load(std::sync::atomic::Ordering::Relaxed),
            "max_query_bytes": self.max_bytes.load(std::sync::atomic::Ordering::Relaxed),
            "total_query_bytes": self.total_bytes.load(std::sync::atomic::Ordering::Relaxed),
        })
    }
}

#[async_trait::async_trait]
impl gents_store::config_client::ConfigRead for MeasuredRead<'_> {
    async fn execute_read(
        &self,
        document: &str,
    ) -> Result<serde_json::Value, gents_store::config_client::ConfigClientError> {
        self.record_input(document.len());
        self.access.execute(document).await
    }

    fn reader_did(&self) -> Option<String> {
        self.access.actor_did()
    }

    async fn execute_read_with_variables(
        &self,
        document: &str,
        variables: &serde_json::Value,
    ) -> Result<serde_json::Value, gents_store::config_client::ConfigClientError> {
        self.record_input(document.len() + variables.to_string().len());
        self.access
            .execute_with_variables(document, variables)
            .await
    }
}

/// Seeds a durable background-completion notification `AgentMessage` bound to
/// `request_doc_id` through the production `TranscriptMessage` writer and
/// links it to its session.
#[allow(clippy::too_many_arguments)]
pub async fn seed_wake_notification_message(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    agent_did: &identity::Did,
    session_id: &str,
    requester_did: Option<&str>,
    request_doc_id: &str,
    suffix: &str,
    sequence: u32,
    created_at: &str,
) -> String {
    use gents_protocol::output::rows::CREATE_AGENT_MESSAGE_MUTATION;
    use gents_protocol::output::{
        MessagePublication, MessageRole, OutputOutcome, TranscriptMessage,
    };
    use gents_store::config_client::session_children::{
        publish_session_children_with_access, stage_inline_session_child_in_txn,
        transcript_message_inline_bound_variables, SessionChildCollection,
    };

    let message_key =
        gents_protocol::background_completion::background_completion_notification_message_key(
            suffix, "tool",
        );
    let message = TranscriptMessage {
        native_request_id: None,
        message_key: message_key.clone(),
        session_id: session_id.to_owned(),
        node_did: node_did.to_owned(),
        requester_did: requester_did.map(str::to_owned),
        request_doc_id: Some(request_doc_id.to_owned()),
        publication: MessagePublication::ToolDelivery {
            tool_call_doc_id: format!("fixture-tool-{suffix}"),
        },
        outcome: OutputOutcome::Complete,
        sequence,
        role: MessageRole::User,
        native_id: None,
        blocks: Vec::new(),
        created_at: created_at.to_owned(),
    };
    let deferred = access
        .transact_write("test.seed_wake_notification", |txn| {
            let message = &message;
            Box::pin(async move {
                let (variables, session_doc_id, inline_linked) =
                    transcript_message_inline_bound_variables(txn, message).await?;
                let created = txn
                    .execute_with_variables(CREATE_AGENT_MESSAGE_MUTATION, &variables)
                    .await?;
                let doc_id = gents_store::graphql::created_doc_id(&created, "AgentMessage")?;
                stage_inline_session_child_in_txn(
                    txn,
                    SessionChildCollection::AgentMessage,
                    &doc_id,
                    &session_doc_id,
                    inline_linked,
                )
                .await
            })
        })
        .await
        .expect("seed wake notification message");
    if let Some(target) = deferred {
        publish_session_children_with_access(access, node_did, agent_did, session_id, &[target])
            .await
            .expect("link wake notification to session");
    }
    message_key
}

#[cfg(test)]
pub(crate) async fn delegated_local_access(
    home: &gents_documents::test_support::SignedHome,
    identity: &dyn gents_store::identity::NodeIdentity,
) -> gents_store::config_client::ConfigAccess {
    use gents_store::config_client::ConfigAccess;

    let endpoint = match home.store.client_access(identity) {
        ConfigAccess::Graphql(endpoint) => endpoint,
        _ => unreachable!("TestStore serves a GraphQL client endpoint"),
    };
    let authorization = endpoint
        .client_authorization()
        .await
        .unwrap()
        .expect("a held client identity mints authorization");
    ConfigAccess::local_as(
        home.store.node.clone(),
        identity::Did::new(identity.did()).unwrap(),
    )
    .with_client_authorization(authorization)
    .unwrap()
}
