//! A served runtime home for desktop tests, configured the way a desktop
//! configures its own runtime: the User client key is the node's native ACP
//! owner, it publishes the Node and provisions managed Agents through its
//! client-signed HTTP endpoint, and every Agent carries a DID the runtime
//! derived from a real `creation_nonce`.

use std::sync::Arc;

use crate::runtime::embedded::EmbeddedHome;
use gents_documents::apply_desired_state_plan;
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_protocol::agent_identity::AgentIdentityBinding;
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity};

/// A real runtime home served over authenticated DefraDB HTTP with node ACP.
pub struct ServedRuntimeHome {
    home: EmbeddedHome,
    user: Arc<dyn NodeIdentity>,
    _user_dir: Option<tempfile::TempDir>,
}

impl ServedRuntimeHome {
    /// A home whose User is a fresh client key and whose Node is published.
    pub async fn start() -> Self {
        let home = Self::start_unpublished().await;
        home.publish_node(serde_json::json!({})).await;
        home
    }

    /// [`Self::start`] before the User publishes the Node.
    pub async fn start_unpublished() -> Self {
        let user_dir = tempfile::tempdir().unwrap();
        let key = user_dir.path().join("user.key");
        let user: Arc<dyn NodeIdentity> = Arc::new(
            nuclei::task::spawn_blocking(move || KeyIdentity::load_or_create(key, None).unwrap())
                .await,
        );
        let mut home = Self::start_unpublished_for(user).await;
        home._user_dir = Some(user_dir);
        home
    }

    /// A home whose User is `user`, such as a desktop client's own key.
    /// `gents init` makes its User the native admin (`HouseholdOwner`); the
    /// User, not the runtime, then creates the Node.
    pub async fn start_unpublished_for(user: Arc<dyn NodeIdentity>) -> Self {
        let home = EmbeddedHome::create_temp("desktop-runtime").await.unwrap();
        assert_ne!(home.did(), user.did(), "the User is not the runtime");
        GrantSet::HouseholdOwner
            .grant(
                &ConfigAccess::local_as(
                    home.node.clone(),
                    ::identity::Did::new(home.did()).unwrap(),
                ),
                &::identity::Did::new(user.did()).unwrap(),
            )
            .await
            .unwrap();
        Self {
            home,
            user,
            _user_dir: None,
        }
    }

    /// Publishes the runtime's Node with `fields` as the User.
    pub async fn publish_node(&self, mut fields: serde_json::Value) {
        fields["node_did"] = self.node_did().into();
        self.apply_as_user("test.served_runtime.node", vec![(Collection::Node, fields)])
            .await;
    }

    pub fn node(&self) -> &Arc<defra_node::Node> {
        &self.home.node
    }

    /// The runtime's DID, which is also its Node document's `node_did`.
    pub fn node_did(&self) -> &str {
        self.home.did()
    }

    pub fn runtime(&self) -> &Arc<dyn NodeIdentity> {
        &self.home.node_identity
    }

    pub fn user(&self) -> &Arc<dyn NodeIdentity> {
        &self.user
    }

    /// The runtime's authenticated DefraDB GraphQL URL.
    pub fn graphql(&self) -> &str {
        self.home.graphql_endpoint()
    }

    pub fn home_path(&self) -> &std::path::Path {
        self.home.path()
    }

    /// The User's endpoint in the shape `ClientRuntime::operator_access` builds.
    pub fn user_endpoint(&self) -> GraphqlEndpoint {
        gents_observe::lifecycle_hooks::compose_endpoint(
            GraphqlEndpoint::as_principal(self.graphql(), self.user.did())
                .with_client_signing_capability(self.user.client_signing_capability().unwrap())
                .unwrap()
                .with_client_signed_agent_creates(),
        )
        .unwrap()
    }

    pub fn user_access(&self) -> ConfigAccess {
        ConfigAccess::Graphql(self.user_endpoint())
    }

    /// The User's authenticated GraphQL without the client-signed create
    /// route: ordinary mutations a raw GraphQL client sends as the native admin.
    pub fn user_graphql_access(&self) -> ConfigAccess {
        ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(self.graphql(), self.user.did())
                .with_client_signing_capability(self.user.client_signing_capability().unwrap())
                .unwrap(),
        )
    }

    /// The runtime's own local access, for effects only the runtime performs
    /// (catalog observations, probe status), never for User configuration.
    pub fn runtime_access(&self) -> ConfigAccess {
        ConfigAccess::local_as(
            self.node().clone(),
            ::identity::Did::new(self.node_did()).unwrap(),
        )
    }

    /// Provisions a managed Agent identity through the runtime's HTTP route,
    /// as the desktop's `ClientRuntime::provision_agent_identity` does.
    pub async fn provision_agent(&self) -> AgentIdentityBinding {
        gents_store::identity::provision_agent_identity_remote(
            &self.user_endpoint(),
            self.node_did(),
        )
        .await
        .unwrap()
    }

    /// Provisions a managed Agent and publishes it as the User with the
    /// inference backend and profile a chat target needs.
    pub async fn publish_chat_agent(&self) -> AgentIdentityBinding {
        let binding = self.provision_agent().await;
        let node_did = self.node_did();
        self.apply_as_user(
            "test.served_runtime.chat_agent",
            vec![
                (
                    Collection::InferenceBackend,
                    serde_json::json!({
                        "node_did": node_did, "backend_id": "backend", "name": "Fixture",
                        "provider_kind": "OpenAiCompatible", "endpoint": "http://localhost:8000/v1",
                        "auth": {"kind": "unauthenticated"},
                    }),
                ),
                (
                    Collection::InferenceProfile,
                    serde_json::json!({
                        "node_did": node_did, "profile_id": "profile",
                        "backend_id": "backend", "model_name": "model",
                    }),
                ),
                (Collection::Agent, self.agent_value(&binding, "profile")),
            ],
        )
        .await;
        binding
    }

    /// Provisions a lead and a worker Agent and publishes them as the User on
    /// an OpenAI-compatible backend at `endpoint` serving `model`. The lead's
    /// tools may start and message the worker as the target named `worker`.
    /// Returns `(lead, worker)`.
    pub async fn publish_delegating_agents(
        &self,
        endpoint: &str,
        model: &str,
    ) -> (AgentIdentityBinding, AgentIdentityBinding) {
        let lead = self.provision_agent().await;
        let worker = self.provision_agent().await;
        let node_did = self.node_did();
        let mut lead_value = self.agent_value(&lead, "profile");
        lead_value["context_id"] = "lead-context".into();
        let mut worker_value = self.agent_value(&worker, "profile");
        worker_value["context_id"] = "worker-context".into();
        self.apply_as_user(
            "test.served_runtime.delegating_agents",
            vec![
                (
                    Collection::InferenceBackend,
                    serde_json::json!({
                        "node_did": node_did, "backend_id": "backend", "name": "Fixture",
                        "provider_kind": "OpenAiCompatible", "endpoint": endpoint,
                        "auth": {"kind": "unauthenticated"}, "max_concurrent": 8,
                    }),
                ),
                (
                    Collection::InferenceProfile,
                    serde_json::json!({
                        "node_did": node_did, "profile_id": "profile",
                        "backend_id": "backend", "model_name": model,
                    }),
                ),
                (
                    Collection::Tools,
                    serde_json::json!({
                        "node_did": node_did, "tools_id": "lead-tools",
                        "agents": {"target_ids": ["worker-target"], "enabled": true},
                    }),
                ),
                (
                    Collection::AgentContext,
                    serde_json::json!({
                        "node_did": node_did, "context_id": "lead-context",
                        "tools_id": "lead-tools",
                    }),
                ),
                (
                    Collection::AgentContext,
                    serde_json::json!({"node_did": node_did, "context_id": "worker-context"}),
                ),
                (
                    Collection::AgentTarget,
                    serde_json::json!({
                        "node_did": node_did, "target_id": "worker-target",
                        "target_node_did": node_did, "agent_did": worker.agent_did,
                        "name": "worker",
                    }),
                ),
                (Collection::Agent, lead_value),
                (Collection::Agent, worker_value),
            ],
        )
        .await;
        (lead, worker)
    }

    /// Runs the runtime over this home until the returned handle is shut
    /// down, as `gents serve` does, once it reports ready.
    pub async fn boot(&self) -> crate::runtime::embedded::RunningRuntime {
        self.boot_with(crate::DocumentRuntimeOptions::default())
            .await
    }

    /// [`Self::boot`] with the operator's `options`.
    pub async fn boot_with(
        &self,
        options: crate::DocumentRuntimeOptions,
    ) -> crate::runtime::embedded::RunningRuntime {
        crate::runtime::embedded::boot_runtime(&self.home, self.runtime().clone(), options)
            .await
            .unwrap()
            .0
    }

    /// The managed Agent's own signed local access, holding the baseline
    /// grants production projects from its Agent document.
    pub async fn agent_access(&self, binding: &AgentIdentityBinding) -> ConfigAccess {
        let agent = gents_store::identity::resolve_agent_identity(self.runtime().as_ref(), binding)
            .unwrap();
        GrantSet::AgentBaseline
            .grant(
                &self.runtime_access(),
                &::identity::Did::new(agent.did()).unwrap(),
            )
            .await
            .unwrap();
        ConfigAccess::local_managed_agent(
            self.node().clone(),
            agent.did().parse().unwrap(),
            agent.as_ref(),
        )
        .unwrap()
    }

    /// The published Agent document's `_docID`, as the User reads it.
    pub async fn agent_doc_id(&self, binding: &AgentIdentityBinding) -> String {
        let response = self
            .user_access()
            .execute(&format!(
                r#"{{ Agent(filter: {{agent_did: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&binding.agent_did)
            ))
            .await
            .unwrap();
        response["data"]["Agent"][0]["_docID"]
            .as_str()
            .expect("published Agent")
            .to_owned()
    }

    /// Creates `session_id` for `requester_did` as the managed Agent and
    /// relates it to that Agent, as the runtime's own sessions are owned.
    /// Returns its document.
    pub async fn agent_session(
        &self,
        binding: &AgentIdentityBinding,
        session_id: &str,
        requester_did: &str,
    ) -> String {
        self.agent_session_naming(binding, session_id, requester_did, None)
            .await
    }

    /// [`Self::agent_session`], indexed under the session it says started it.
    pub async fn agent_session_naming(
        &self,
        binding: &AgentIdentityBinding,
        session_id: &str,
        requester_did: &str,
        starter: Option<&gents_protocol::session::SessionReference>,
    ) -> String {
        let agent_doc = self.agent_doc_id(binding).await;
        let node_did = self.node_did().to_owned();
        let agent_did = binding.agent_did.clone();
        self.agent_access(binding)
            .await
            .transact_write("test.served_runtime.agent_session", |txn| {
                let (node_did, agent_did, agent_doc) = (&node_did, &agent_did, &agent_doc);
                Box::pin(async move {
                    let response = txn
                        .execute_with_variables(
                            "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) {_docID} }",
                            &serde_json::json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentSession", serde_json::json!({
                                "node_did": node_did, "session_id": session_id,
                                "requester_did": requester_did, "agent_did": agent_did,
                                "created_at": "2026-10-24T00:00:00Z",
                                "relationships_pending": false,
                                "started_by_node_did": starter.map(|source| &source.node_did),
                                "started_by_session_id": starter.map(|source| &source.session_id),
                            })).await}),
                        )
                        .await?;
                    let session_doc =
                        gents_store::graphql::created_doc_id(&response, "AgentSession")?;
                    txn.add_resource_relationship(
                        "AgentSession",
                        &session_doc,
                        "parent",
                        "agents",
                        agent_doc,
                    )
                    .await?;
                    txn.add_actor_relationship(
                        "AgentSession",
                        &session_doc,
                        "working_agent",
                        &agent_did.parse()?,
                    )
                    .await?;
                    gents_session::session::interrupt_marker::create_in_txn(
                        txn,
                        &session_doc,
                        node_did,
                        session_id,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(session_doc)
                })
            })
            .await
            .unwrap()
    }

    /// The canonical Agent document value for `binding` on this runtime.
    pub fn agent_value(
        &self,
        binding: &AgentIdentityBinding,
        profile_id: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "node_did": self.node_did(), "agent_did": binding.agent_did,
            "creation_nonce": binding.creation_nonce,
            "inference_profile_id": profile_id,
        })
    }

    pub async fn agent_value_for_create(
        &self,
        binding: &AgentIdentityBinding,
        profile_id: &str,
    ) -> serde_json::Value {
        let context_id = format!("{}:context", binding.agent_did);
        self.apply_as_user(
            "test.served_runtime.agent_context",
            vec![(
                Collection::AgentContext,
                serde_json::json!({
                    "node_did": self.node_did(),
                    "context_id": context_id,
                    "system_prompt": "Follow the test user's request.",
                }),
            )],
        )
        .await;
        let mut agent = self.agent_value(binding, profile_id);
        agent["display_name"] = serde_json::json!("Fixture Agent");
        agent["context_id"] = serde_json::json!(context_id);
        agent
    }

    /// A fresh DID that no Node or Agent on this store uses yet.
    pub async fn fresh_did(&self) -> String {
        let directory = tempfile::tempdir().unwrap();
        let key = directory.path().join("foreign.key");
        nuclei::task::spawn_blocking(move || KeyIdentity::load_or_create(key, None).unwrap())
            .await
            .did()
            .to_owned()
    }

    /// Publishes, as the User, a second Node scope on this store for a
    /// [`Self::fresh_did`], so scope checks have a same-named neighbour.
    /// Returns its DID.
    pub async fn publish_foreign_node(&self) -> String {
        let node_did = self.fresh_did().await;
        self.apply_as_user(
            "test.served_runtime.foreign_node",
            vec![(Collection::Node, serde_json::json!({"node_did": node_did}))],
        )
        .await;
        node_did
    }

    /// Applies `documents` in one desired-state plan as the User.
    pub async fn apply_as_user(
        &self,
        operation: &'static str,
        documents: Vec<(Collection, serde_json::Value)>,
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
        self.user_access()
            .transact_write(operation, |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
    }

    /// Routes `core` to this runtime as its co-hosted local runtime, so its
    /// operator access is the User's client-signed endpoint here.
    pub async fn shutdown(self) {
        self.home.node.shutdown().await.unwrap();
    }
}

/// A proxy in front of a runtime's GraphQL endpoint that holds every request
/// whose body `held` selects until the test releases it, so a test can change
/// the runtime while that read is in flight. Each held or plain request gets
/// its own connection, so none bypasses inspection on a pooled one;
/// subscriptions stream through untouched.
pub struct GatedRuntimeProxy {
    url: String,
    held: nuclei::sync::mpsc::UnboundedReceiver<HeldRequest>,
    task: nuclei::Task<()>,
}

/// A request the proxy holds; dropping it without [`Self::release`] fails it.
pub struct HeldRequest {
    pub body: String,
    release: nuclei::sync::oneshot::Sender<()>,
}

impl HeldRequest {
    pub fn release(self) {
        let _ = self.release.send(());
    }
}

impl GatedRuntimeProxy {
    /// Selects a node's snapshot read: the one request that reads the Node
    /// together with its readiness and its datastore tool surfaces.
    pub fn node_snapshot(body: &str) -> bool {
        [": Node(", ": NodeReadiness(", ": DatastoreToolSurface("]
            .iter()
            .all(|root| body.contains(root))
    }

    pub async fn start(upstream_graphql: &str, held: fn(&str) -> bool) -> Self {
        let upstream = upstream_graphql
            .strip_prefix("http://")
            .and_then(|rest| rest.split('/').next())
            .expect("an http runtime GraphQL URL")
            .to_owned();
        let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
        let (held_tx, held_rx) = nuclei::sync::mpsc::unbounded_channel();
        let task = nuclei::spawn(async move {
            let mut connections = nuclei::task::JoinSet::new();
            loop {
                nuclei::select! {
                    accepted = listener.accept() => {
                        let Ok((client, _)) = accepted else { break };
                        connections.spawn(forward(client, upstream.clone(), held, held_tx.clone()));
                    }
                    _ = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        });
        Self {
            url,
            held: held_rx,
            task,
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// The next held request, in arrival order.
    pub async fn next(&mut self) -> HeldRequest {
        nuclei::time::timeout(std::time::Duration::from_secs(15), self.held.recv())
            .await
            .expect("a held runtime request")
            .expect("proxy running")
    }
}

impl Drop for GatedRuntimeProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn forward(
    mut client: nuclei::net::TcpStream,
    upstream: String,
    held: fn(&str) -> bool,
    held_tx: nuclei::sync::mpsc::UnboundedSender<HeldRequest>,
) {
    use nuclei::io::{AsyncReadExt, AsyncWriteExt};
    let mut request = Vec::new();
    let mut buffer = [0_u8; 8192];
    let (head_end, length) = loop {
        let Ok(read) = client.read(&mut buffer).await else {
            return;
        };
        if read == 0 {
            return;
        }
        request.extend_from_slice(&buffer[..read]);
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or_default();
            break (end, length);
        }
    };
    while request.len() < head_end + 4 + length {
        let Ok(read) = client.read(&mut buffer).await else {
            return;
        };
        if read == 0 {
            return;
        }
        request.extend_from_slice(&buffer[..read]);
    }
    let head = String::from_utf8_lossy(&request[..head_end]).to_ascii_lowercase();
    if !head.contains("accept: text/event-stream") {
        let line_end = request.windows(2).position(|w| w == b"\r\n").unwrap() + 2;
        request.splice(line_end..line_end, b"connection: close\r\n".iter().copied());
        let body = String::from_utf8_lossy(&request[request.len() - length..]).into_owned();
        if held(&body) {
            let (release, released) = nuclei::sync::oneshot::channel();
            if held_tx.send(HeldRequest { body, release }).is_err() || released.await.is_err() {
                return;
            }
        }
    }
    let Ok(mut server) = nuclei::net::TcpStream::connect(&upstream).await else {
        return;
    };
    if server.write_all(&request).await.is_err() {
        return;
    }
    let _ = nuclei::io::copy_bidirectional(&mut client, &mut server).await;
}

/// An HTTP proxy in front of a served runtime that forwards every request to
/// the runtime and can withhold its replies: the runtime applies what it
/// receives while the caller sees a failed transport. It counts the
/// client-signed creates (`/client-sign` WebSocket upgrades) it forwards.
pub struct ReplyLossProxy {
    url: String,
    creates: Arc<std::sync::atomic::AtomicUsize>,
    arm: Arc<std::sync::atomic::AtomicBool>,
    commit: Arc<std::sync::atomic::AtomicBool>,
    losing: Arc<std::sync::atomic::AtomicBool>,
    task: nuclei::Task<()>,
}

impl ReplyLossProxy {
    pub async fn start(graphql: &str) -> Self {
        use nuclei::io::{AsyncReadExt, AsyncWriteExt};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let upstream: std::net::SocketAddr = url::Url::parse(graphql)
            .unwrap()
            .socket_addrs(|| None)
            .unwrap()[0];
        let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
        let creates = Arc::new(AtomicUsize::new(0));
        let arm = Arc::new(AtomicBool::new(false));
        let commit = Arc::new(AtomicBool::new(false));
        let losing = Arc::new(AtomicBool::new(false));
        let (counted, armed, committing, lost) =
            (creates.clone(), arm.clone(), commit.clone(), losing.clone());
        let task = nuclei::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let (counted, armed, committing, lost) = (
                    counted.clone(),
                    armed.clone(),
                    committing.clone(),
                    lost.clone(),
                );
                nuclei::spawn(async move {
                    let _ = async {
                        let mut request = Vec::new();
                        let header_end = loop {
                            let mut bytes = [0u8; 4096];
                            let count = client.read(&mut bytes).await?;
                            if count == 0 {
                                return Ok::<(), std::io::Error>(());
                            }
                            request.extend_from_slice(&bytes[..count]);
                            if let Some(index) =
                                request.windows(4).position(|part| part == b"\r\n\r\n")
                            {
                                break index + 4;
                            }
                        };
                        let headers = String::from_utf8_lossy(&request[..header_end]).into_owned();
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        while request.len() < header_end + length {
                            let mut bytes = [0u8; 4096];
                            let count = client.read(&mut bytes).await?;
                            if count == 0 {
                                return Ok(());
                            }
                            request.extend_from_slice(&bytes[..count]);
                        }
                        let mut server = nuclei::net::TcpStream::connect(upstream).await?;
                        let start = headers.lines().next().unwrap_or_default();
                        if start.contains("/client-sign") {
                            counted.fetch_add(1, Ordering::SeqCst);
                            if armed.swap(false, Ordering::SeqCst) {
                                committing.store(true, Ordering::SeqCst);
                            }
                            server.write_all(&request).await?;
                            nuclei::io::copy_bidirectional(&mut client, &mut server).await?;
                            return Ok(());
                        }
                        let forwarded = headers
                            .lines()
                            .filter(|line| {
                                !line.is_empty()
                                    && !line.to_ascii_lowercase().starts_with("connection:")
                            })
                            .collect::<Vec<_>>()
                            .join("\r\n");
                        server
                            .write_all(format!("{forwarded}\r\nConnection: close\r\n\r\n").as_bytes())
                            .await?;
                        server.write_all(&request[header_end..]).await?;
                        let mut reply = Vec::new();
                        server.read_to_end(&mut reply).await?;
                        // The create's own relationship writes and reads stay
                        // answered; loss starts at the transaction commit.
                        if start.starts_with("POST /api/v0/tx/")
                            && committing.swap(false, Ordering::SeqCst)
                        {
                            lost.store(true, Ordering::SeqCst);
                        }
                        if lost.load(Ordering::SeqCst) {
                            client
                                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await?;
                        } else {
                            client.write_all(&reply).await?;
                        }
                        client.shutdown().await
                    }
                    .await;
                })
                .detach();
            }
        });
        Self {
            url,
            creates,
            arm,
            commit,
            losing,
            task,
        }
    }

    /// The User's client-signed endpoint, reached through this proxy.
    pub fn user_access(&self, user: &dyn NodeIdentity) -> ConfigAccess {
        ConfigAccess::Graphql(
            GraphqlEndpoint::as_principal(&self.url, user.did())
                .with_client_signing_capability(user.client_signing_capability().unwrap())
                .unwrap()
                .with_client_signed_agent_creates(),
        )
    }

    /// From the commit of the transaction that carries the next client-signed
    /// create, the runtime still applies every request but each reply is lost,
    /// until [`Self::restore`].
    pub fn lose_replies_after_next_create(&self) {
        self.arm.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn restore(&self) {
        self.arm.store(false, std::sync::atomic::Ordering::SeqCst);
        self.commit
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.losing
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Client-signed creates forwarded to the runtime.
    pub fn creates(&self) -> usize {
        self.creates.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for ReplyLossProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// v0.19.0's declarations of one runtime-local and one enrollment collection,
/// unchanged at v1.0.0-rc1 apart from a renamed field: both branchable, and
/// with no identity policy.
const OTHER_VERSION_SCHEMA: [(&str, &str); 2] = [
    (
        "CompactionConfig",
        r#"type CompactionConfig @branchable @index(fields: ["agent_did", "compaction_id"], unique: true) {
    compaction_id: String
    agent_did: String @index
    display_name: String
    strategy: String
    threshold: Float
    keep_recent_tokens: Int
    tool_result_max_chars: Int
    summary_max_output_tokens: Int
    summary_file_list_max: Int
    inference_profile_id: String @index
    tags: [String!]
    updated_at: DateTime @index(direction: DESC)
}"#,
    ),
    (
        "NetworkEnrollmentRequest",
        r#"type NetworkEnrollmentRequest @branchable {
    protocol_version: Int @immutable
    request_id: String @index(unique: true) @immutable
    request_digest: String @index @immutable
    offer_id: String @index @immutable
    offer_token: String @immutable
    challenge: String @index(unique: true) @immutable
    network_id: String @index @immutable
    admin_did: String @index @immutable
    server_peer: String @immutable
    candidate_did: String @index @immutable
    candidate_peer: String @index @immutable
    candidate_ticket: String @immutable
    owner_agent: String @index @immutable
    profile: String @immutable
    client_nonce: String @immutable
    issued_at: DateTime @immutable
    expires_at: DateTime @immutable
    candidate_sig: String @immutable
}"#,
    ),
];

/// A client store with another version's schema, written through the
/// schema owner with that version's declarations. `enrolled` adds the
/// enrollment row onboarding wrote, which this build's document projector
/// refuses while the store opens; without it the store opens and the
/// schema owner refuses it. `encrypted` records a file-custody key first,
/// as a store this build's upgrade already encrypted.
pub async fn write_other_version_client_store(
    paths: &gents_store::client_journal::paths::DesktopPaths,
    enrolled: bool,
    encrypted: bool,
) {
    use gents_store::local::store_key::{StoreEncryption, StoreKeyCustodyChoice};
    paths.ensure_root_dirs().await.unwrap();
    let identity =
        gents_store::client_journal::principal_identity::PrincipalIdentity::load_or_create(paths)
            .await
            .unwrap();
    let mut builder = defra_node::Node::builder()
        .data_path(paths.node_data_dir())
        .with_storage_backend(defra_node::StorageBackend::Regolith)
        .with_signing_key(defra_node::SigningKey::Ed25519(
            identity.private_key_bytes().to_vec(),
        ));
    if encrypted {
        let record = StoreEncryption::prepare(
            StoreKeyCustodyChoice::File,
            paths.store_key_path(),
            paths.node_data_dir(),
        )
        .unwrap();
        std::fs::write(
            paths.store_encryption_path(),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        let key = record
            .initialize(paths.store_key_path(), paths.node_data_dir())
            .unwrap();
        builder = key.encrypt(builder);
    }
    let node = builder.build().await.unwrap();
    let baseline =
        OTHER_VERSION_SCHEMA.map(
            |(name, sdl)| gents_store::schema::catalog::BaselineCollection {
                name,
                sdl,
                expected_version: None,
                expected_collection_id: None,
            },
        );
    let catalog = gents_store::schema::catalog::Catalog {
        baseline: &baseline,
        ordinary_indexes: &[],
    };
    gents_store::schema::catalog::ensure(&node, &catalog)
        .await
        .unwrap();
    if enrolled {
        let created = node
            .execute(r#"mutation { create_NetworkEnrollmentRequest(input: { request_id: "onboarding" }) { _docID } }"#)
            .await;
        assert!(!created.has_errors(), "{:?}", created.errors);
    }
    node.shutdown().await.unwrap();
}

/// Runs this build's encryption upgrade on a plaintext client store and stops
/// before the client records its key, as a start interrupted after the
/// upgrade promoted its stage. Returns the record that start would write.
pub async fn encrypt_client_store_without_its_record(
    paths: &gents_store::client_journal::paths::DesktopPaths,
) -> gents_store::local::store_key::StoreEncryption {
    use gents_store::local::store_key::{upgrade, StoreEncryption, StoreKeyCustodyChoice};
    let data = paths.node_data_dir();
    let record = StoreEncryption::prepare(
        StoreKeyCustodyChoice::File,
        paths.store_key_path(),
        &upgrade::staging_path(data),
    )
    .unwrap();
    upgrade::begin(data, &record).unwrap();
    let key = record
        .initialize(
            paths.store_key_path(),
            &upgrade::key_store_path(data).unwrap(),
        )
        .unwrap();
    upgrade::encrypt_existing(data, &record, &key)
        .await
        .unwrap();
    record
}
