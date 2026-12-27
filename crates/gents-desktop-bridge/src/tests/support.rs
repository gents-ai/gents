use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::client_runtime::ClientRuntime;
use gents_protocol::job::JobProgress;
use gents_store::client_journal::paths::DesktopPaths;
use gents_store::graphql::escape_graphql_string;
use tempfile::TempDir;

pub async fn boot_core() -> (Arc<ClientRuntime>, TempDir) {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let paths = DesktopPaths::from_root(tempdir.path());
    let core = ClientRuntime::start_with_paths_and_options(
        paths,
        crate::client_test_support::file_journal_options(),
    )
    .await
    .expect("core starts");
    (Arc::new(core), tempdir)
}

/// A desktop client whose own key is the User of a served runtime it routes
/// to, with a published chat Agent: the shape a desktop reaches its runtime in.
pub struct ServedDesktop {
    pub core: Arc<ClientRuntime>,
    pub runtime: gents::client_test_support::ServedRuntimeHome,
    pub agent: gents_protocol::agent_identity::AgentIdentityBinding,
    _directory: TempDir,
}

pub async fn served_desktop() -> ServedDesktop {
    let directory = tempfile::tempdir().unwrap();
    let core = Arc::new(
        ClientRuntime::start_with_paths_and_options(
            DesktopPaths::from_root(directory.path()),
            crate::client_test_support::file_journal_options(),
        )
        .await
        .unwrap(),
    );
    let (runtime, agent) = served_runtime_for(&core).await;
    ServedDesktop {
        core,
        runtime,
        agent,
        _directory: directory,
    }
}

/// A served runtime whose User is `core`'s key, with a published chat Agent,
/// routed from `core` by `route`.
pub async fn served_runtime_for(
    core: &Arc<ClientRuntime>,
) -> (
    gents::client_test_support::ServedRuntimeHome,
    gents_protocol::agent_identity::AgentIdentityBinding,
) {
    let runtime = gents::client_test_support::ServedRuntimeHome::start_unpublished_for(Arc::new(
        core.node_identity().clone(),
    ))
    .await;
    runtime.publish_node(serde_json::json!({})).await;
    let agent = runtime.publish_chat_agent().await;
    crate::client_test_support::connect_runtime(&runtime, core).await;
    (runtime, agent)
}

/// A desktop client whose key is the User of two served runtimes: the first
/// through a managed enrollment route, the second as a standard peer.
pub async fn served_desktop_pair() -> (
    ServedDesktop,
    gents::client_test_support::ServedRuntimeHome,
    gents_protocol::agent_identity::AgentIdentityBinding,
) {
    let directory = tempfile::tempdir().unwrap();
    let core = Arc::new(
        ClientRuntime::start_with_paths_and_options(
            DesktopPaths::from_root(directory.path()),
            crate::client_test_support::file_journal_options(),
        )
        .await
        .unwrap(),
    );
    let (runtime, agent) = served_runtime_for(&core).await;
    let (second, second_agent) = served_runtime_for(&core).await;
    (
        ServedDesktop {
            core,
            runtime,
            agent,
            _directory: directory,
        },
        second,
        second_agent,
    )
}

impl ServedDesktop {
    pub fn node_did(&self) -> &str {
        self.runtime.node_did()
    }

    pub async fn shutdown(self) {
        self.core.shutdown().await.unwrap();
        self.runtime.shutdown().await;
    }
}

/// The model a [`RunningDesktop`]'s scripted provider serves.
pub const SCRIPTED_MODEL: &str = "scripted-model";

/// A desktop routed to a served runtime that is running its owned loop on a
/// scripted provider, with a lead Agent that may start and message a worker
/// Agent. Requests, sessions and their tool calls are the runtime's own.
pub struct RunningDesktop {
    pub core: Arc<ClientRuntime>,
    pub runtime: gents::client_test_support::ServedRuntimeHome,
    pub lead: gents_protocol::agent_identity::AgentIdentityBinding,
    pub worker: gents_protocol::agent_identity::AgentIdentityBinding,
    pub provider: gents_inference::test_support::scripted_backend::ScriptedBackend,
    running: Option<gents::runtime::embedded::RunningRuntime>,
    _directory: TempDir,
}

impl RunningDesktop {
    pub async fn start(
        plans: Vec<gents_inference::test_support::scripted_backend::StreamPlan>,
    ) -> Self {
        Self::start_with_files(plans, None).await
    }

    /// [`Self::start`] with Agents that edit the files under `root`, on a
    /// runtime another User set up and that approved this desktop: it holds
    /// what native document ACP grants it and no administrator bypass.
    pub async fn start_with_files(
        plans: Vec<gents_inference::test_support::scripted_backend::StreamPlan>,
        root: Option<&std::path::Path>,
    ) -> Self {
        let provider =
            gents_inference::test_support::scripted_backend::ScriptedBackend::start_with_plans(
                SCRIPTED_MODEL,
                plans,
            )
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let core = Arc::new(
            ClientRuntime::start_with_paths_and_options(
                DesktopPaths::from_root(directory.path()),
                crate::client_test_support::file_journal_options(),
            )
            .await
            .unwrap(),
        );
        let runtime = match root {
            Some(_) => gents::client_test_support::ServedRuntimeHome::start_unpublished().await,
            None => {
                gents::client_test_support::ServedRuntimeHome::start_unpublished_for(Arc::new(
                    core.node_identity().clone(),
                ))
                .await
            }
        };
        runtime.publish_node(serde_json::json!({})).await;
        let (lead, worker) = runtime
            .publish_delegating_agents(provider.endpoint(), SCRIPTED_MODEL)
            .await;
        runtime
            .apply_as_user(
                "test.served_runtime.default_agent",
                vec![(
                    gents_store::collection::Collection::DefaultAgentSelection,
                    serde_json::json!({
                        "node_did": runtime.node_did(),
                        "default_agent_did": lead.agent_did,
                    }),
                )],
            )
            .await;
        let mut options = gents::DocumentRuntimeOptions::default();
        if let Some(root) = root {
            options.tool_ceiling = gents_tools::surface::ToolCeiling::readwrite(root);
            runtime
                .apply_as_user(
                    "test.served_runtime.lead_files",
                    vec![
                        (
                            gents_store::collection::Collection::Tools,
                            serde_json::json!({
                                "node_did": runtime.node_did(),
                                "tools_id": "lead-tools",
                                "agents": {"target_ids": ["worker-target"], "enabled": true},
                                "host": {"root": root, "files": {"mode": "ReadWrite"}},
                            }),
                        ),
                        (
                            gents_store::collection::Collection::Tools,
                            serde_json::json!({
                                "node_did": runtime.node_did(),
                                "tools_id": "worker-tools",
                                "agents": {"enabled": true},
                                "host": {"root": root, "files": {"mode": "ReadWrite"}},
                            }),
                        ),
                        (
                            gents_store::collection::Collection::AgentContext,
                            serde_json::json!({
                                "node_did": runtime.node_did(),
                                "context_id": "worker-context",
                                "tools_id": "worker-tools",
                            }),
                        ),
                    ],
                )
                .await;
            gents_session::surface_root::root_publication::set_workspace_root_with_readers(
                &runtime.user_access(),
                runtime.node_did(),
                root.to_str().unwrap(),
                None,
                true,
                &[lead.agent_did.clone(), worker.agent_did.clone()],
            )
            .await
            .unwrap();
            approve_desktop(&runtime, &core, Some(runtime.home_path())).await;
        }
        crate::client_test_support::connect_runtime(&runtime, &core).await;
        let running = runtime.boot_with(options).await;
        Self {
            core,
            runtime,
            lead,
            worker,
            provider,
            running: Some(running),
            _directory: directory,
        }
    }

    pub fn node_did(&self) -> &str {
        self.runtime.node_did()
    }

    /// The User's DID, the requester of the sessions the desktop starts.
    pub fn user_did(&self) -> String {
        self.core.node_identity().did().to_owned()
    }

    /// Submits `content` as the User's `request_id` in `session_id` for the
    /// lead Agent. Returns the request's document.
    pub async fn send(&self, session_id: &str, request_id: &str, content: &str) -> String {
        self.send_shaped(session_id, request_id, |create| {
            create.content = content.to_owned()
        })
        .await
    }

    /// [`Self::send`] with `shape` setting the content and input.
    pub async fn send_shaped(
        &self,
        session_id: &str,
        request_id: &str,
        shape: impl FnOnce(&mut gents_protocol::request_admission::AgentRequestCreate),
    ) -> String {
        submit_signed(
            &self.core.operator_access(self.node_did()).unwrap(),
            self.core.node_identity(),
            &self.runtime,
            &self.lead,
            session_id,
            request_id,
            shape,
        )
        .await
        .unwrap()
    }

    /// Reads `query` as the User until `ready` accepts its data.
    pub async fn wait_for(
        &self,
        what: &str,
        query: &str,
        ready: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let access = self.runtime.user_access();
        let deadline = nuclei::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut updates = self
            .runtime
            .node()
            .subscribe(&[gents::defra_node::EventName::Update]);
        loop {
            let data = access.execute(query).await.unwrap()["data"].clone();
            if ready(&data) {
                return data;
            }
            if !matches!(
                nuclei::time::timeout_at(deadline, updates.recv()).await,
                Ok(Some(_))
            ) {
                let state = access
                    .execute("{ AgentRequest { request_id session_id requester_did lifecycle_state failure_reason caused_by_parent_tool_call_id } AgentToolCall { tool_call_id tool_name lifecycle_state status } AgentOutputSegment { payload } }")
                    .await;
                panic!("timed out waiting for {what}: {data}; runtime state: {state:?}");
            }
        }
    }

    /// Waits until the request `request_doc` is in `state`; returns its row.
    pub async fn wait_for_request_state(
        &self,
        request_doc: &str,
        state: &str,
    ) -> serde_json::Value {
        self.wait_for(
            &format!("request {request_doc} {state}"),
            &format!(
                r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID request_id session_id requester_did lifecycle_state }} }}"#,
                escape_graphql_string(request_doc)
            ),
            |data| data["AgentRequest"][0]["lifecycle_state"] == state,
        )
        .await["AgentRequest"][0]
            .clone()
    }

    /// Waits for the request the tool call `tool_call_id` caused to reach
    /// `state`; returns its row.
    pub async fn wait_for_caused(&self, tool_call_id: &str, state: &str) -> serde_json::Value {
        self.wait_for(
            &format!("request caused by {tool_call_id} {state}"),
            &format!(
                r#"{{ AgentRequest(filter: {{ caused_by_parent_tool_call_id: {{ _eq: "{}" }} }}) {{ _docID request_id session_id requester_did lifecycle_state }} }}"#,
                escape_graphql_string(tool_call_id)
            ),
            |data| {
                data["AgentRequest"]
                    .as_array()
                    .is_some_and(|rows| rows.len() == 1 && rows[0]["lifecycle_state"] == state)
            },
        )
        .await["AgentRequest"][0]
            .clone()
    }

    /// Publishes where the runtime serves, which its Agents need to start one
    /// another's sessions.
    pub fn publish_endpoint(&self) {
        std::fs::write(
            self.runtime
                .home_path()
                .join(gents_store::local::home::RUNTIME_STATE_FILE_NAME),
            serde_json::json!({
                "graphql": self.runtime.graphql(),
                "node_name": "Served Runtime",
                "node_did": self.node_did(),
            })
            .to_string(),
        )
        .unwrap();
    }

    pub async fn shutdown(mut self) {
        drop(self.provider);
        if let Some(running) = self.running.take() {
            running.shutdown().await.unwrap();
        }
        self.core.shutdown().await.unwrap();
        self.runtime.shutdown().await;
    }
}

/// `core` asks for access to `runtime` and the User who set it up approves.
pub async fn approve_desktop(
    runtime: &gents::client_test_support::ServedRuntimeHome,
    core: &ClientRuntime,
    local_home: Option<&std::path::Path>,
) -> String {
    use gents_protocol::client_access::{ClientAccessDecision, DecideClientAccess};
    let requested = core
        .request_runtime_access(gents_protocol::runtime_connection::RuntimeConnection {
            node_did: runtime.node_did().into(),
            label: "Served Runtime".into(),
            graphql: runtime.graphql().into(),
            local_node_home: local_home.map(|path| path.to_string_lossy().into_owned()),
            access_request: None,
            access_state: None,
        })
        .await
        .unwrap();
    runtime
        .user_endpoint()
        .decide_runtime_access(&DecideClientAccess {
            node_did: runtime.node_did().into(),
            request_id: requested.request_id.clone(),
            decision: ClientAccessDecision::Approve,
        })
        .await
        .unwrap();
    requested.request_id
}

/// The session lineage a running runtime produces from a User's request:
/// in `sess_parent` the lead Agent starts a worker session with `agent_new`
/// (`tc_start`), then messages it (`tc_message`) and a session it opened as a
/// client (`sess_existing`, `tc_existing`). `sess_unrelated` is a User
/// session nothing started or messaged. Ids are the runtime's own.
pub struct ProvenanceFixture {
    pub desktop: RunningDesktop,
    pub parent_doc: String,
    pub child_session: String,
    pub child_opening: String,
    pub child_message: String,
    pub existing_message: String,
}

impl ProvenanceFixture {
    pub async fn shutdown(self) {
        self.desktop.shutdown().await;
    }
}

pub async fn provenance_fixture() -> ProvenanceFixture {
    use gents_inference::test_support::scripted_backend::{
        StreamChunk, StreamPlan, StreamResponse, StreamScript,
    };

    let held = |marker: &'static str| {
        StreamPlan::current_authored_user(
            marker,
            vec![StreamResponse::Stream(StreamScript::paused(
                marker,
                ["working"],
            ))],
        )
    };
    let completes = |marker: &'static str| {
        StreamPlan::current_authored_user(marker, vec![StreamResponse::completes(marker, ["done"])])
    };
    let desktop = RunningDesktop::start(vec![
        StreamPlan::current_authored_user(
            "PARENT-OPENS-WORK",
            vec![StreamResponse::streams(
                "PARENT-OPENS-WORK",
                vec![StreamChunk::tool_call(
                    "tc_start",
                    "agent",
                    serde_json::json!({"argv": ["new", "worker"], "options": {"prompt": "CHILD-OPENING-WORK"}})
                        .to_string(),
                )],
            )],
        ),
        completes("CHILD-OPENING-WORK"),
        held("CHILD-FOLLOW-UP"),
        completes("EXISTING-OPENING-WORK"),
        held("EXISTING-FOLLOW-UP"),
        held("UNRELATED-WORK"),
    ])
    .await;
    desktop
        .provider
        .enable_dynamic_followups("PARENT-OPENS-WORK");

    // The lead Agent opens `sess_existing` with itself as a client.
    let lead = gents_store::identity::resolve_agent_identity(
        desktop.runtime.runtime().as_ref(),
        &desktop.lead,
    )
    .unwrap();
    let existing = submit_signed(
        &desktop.runtime.agent_access(&desktop.lead).await,
        lead.as_ref(),
        &desktop.runtime,
        &desktop.lead,
        "sess_existing",
        "req_existing_1",
        |create| create.content = "EXISTING-OPENING-WORK".into(),
    )
    .await
    .unwrap();
    desktop.wait_for_request_state(&existing, "completed").await;
    let unrelated = desktop
        .send("sess_unrelated", "req_unrelated", "UNRELATED-WORK")
        .await;
    desktop
        .wait_for_request_state(&unrelated, "processing")
        .await;

    let parent_doc = desktop
        .send("sess_parent", "req_parent", "PARENT-OPENS-WORK")
        .await;
    let opening = desktop.wait_for_caused("tc_start", "completed").await;
    let child_session = opening["session_id"].as_str().unwrap().to_owned();
    desktop.provider.enqueue_response(
        "PARENT-OPENS-WORK",
        StreamResponse::streams(
            "PARENT-OPENS-WORK",
            vec![
                StreamChunk::tool_call(
                    "tc_message",
                    "agent",
                    serde_json::json!({"argv": ["message", child_session], "options": {"message": "CHILD-FOLLOW-UP"}})
                        .to_string(),
                ),
                StreamChunk::tool_call(
                    "tc_existing",
                    "agent",
                    serde_json::json!({"argv": ["message", "sess_existing"], "options": {"message": "EXISTING-FOLLOW-UP"}})
                        .to_string(),
                ),
            ],
        ),
    );
    desktop.provider.enqueue_response(
        "PARENT-OPENS-WORK",
        StreamResponse::completes("PARENT-OPENS-WORK", ["parent done"]),
    );
    let message = desktop.wait_for_caused("tc_message", "processing").await;
    let existing_message = desktop.wait_for_caused("tc_existing", "processing").await;
    desktop
        .wait_for_request_state(&parent_doc, "completed")
        .await;
    ProvenanceFixture {
        parent_doc,
        child_session,
        child_opening: opening["request_id"].as_str().unwrap().to_owned(),
        child_message: message["request_id"].as_str().unwrap().to_owned(),
        existing_message: existing_message["request_id"].as_str().unwrap().to_owned(),
        desktop,
    }
}

/// Submits `request_id` in `session_id` as `core`'s User through the client
/// admission owner, reserving the session first. Returns its document.
pub async fn submit_request(
    core: &ClientRuntime,
    runtime: &gents::client_test_support::ServedRuntimeHome,
    agent: &gents_protocol::agent_identity::AgentIdentityBinding,
    session_id: &str,
    request_id: &str,
) -> String {
    try_submit_request(core, runtime, agent, session_id, request_id)
        .await
        .unwrap()
}

/// [`submit_request`], returning the owner's refusal.
pub async fn try_submit_request(
    core: &ClientRuntime,
    runtime: &gents::client_test_support::ServedRuntimeHome,
    agent: &gents_protocol::agent_identity::AgentIdentityBinding,
    session_id: &str,
    request_id: &str,
) -> anyhow::Result<String> {
    submit_signed(
        &runtime.user_access(),
        core.node_identity(),
        runtime,
        agent,
        session_id,
        request_id,
        |create| create.content = format!("{request_id} text"),
    )
    .await
}

/// Submits `request_id` in `session_id` for `agent`, signed by `signer` as
/// its requester, through the client admission owner on `access` (the
/// signer's own access), reserving the session first. `shape` sets the
/// content and input before signing. Returns the request's document.
pub async fn submit_signed(
    access: &gents_store::config_client::ConfigAccess,
    signer: &dyn gents_store::identity::NodeIdentity,
    runtime: &gents::client_test_support::ServedRuntimeHome,
    agent: &gents_protocol::agent_identity::AgentIdentityBinding,
    session_id: &str,
    request_id: &str,
    shape: impl FnOnce(&mut gents_protocol::request_admission::AgentRequestCreate),
) -> anyhow::Result<String> {
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
    };

    let requester = signer.did().to_owned();
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        request_id,
        RequestScope::new(runtime.node_did(), &requester, &agent.agent_did, session_id),
        String::new(),
        "interactive",
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        AgentRequestAdmissionRecord::client(&requester),
    );
    shape(&mut create);
    create.session_doc_id =
        Some(gents_session::request::lifecycle::reserve_goal_session(access, &create).await?);
    create.agent_doc_id = Some(runtime.agent_doc_id(agent).await);
    gents_session::request::admission::sign_agent_request_create(signer, &mut create).await?;
    gents_session::request::lifecycle::submit_client_request(access, &create).await?;
    let response = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }}, session_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            escape_graphql_string(request_id),
            escape_graphql_string(session_id),
        ))
        .await?;
    Ok(response["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("submitted request is not readable"))?
        .to_owned())
}

/// Ends the pending request `doc_id` failed with `reason`, as its working
/// Agent rejects its admission through the request lifecycle owner.
pub async fn reject_admission(
    runtime: &gents::client_test_support::ServedRuntimeHome,
    agent: &gents_protocol::agent_identity::AgentIdentityBinding,
    doc_id: &str,
    reason: &str,
) {
    let access = runtime.agent_access(agent).await;
    let response = access
        .execute(&format!(
            "{{ AgentRequest(filter: {{ _docID: {{ _eq: \"{}\" }} }}) {{ {} }} }}",
            escape_graphql_string(doc_id),
            gents_protocol::row::AGENT_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
    let mut lifecycle = gents_session::request::lifecycle::RequestLifecycle::new_with_node_did(
        runtime.node().clone(),
        row.try_into().unwrap(),
        300,
    );
    let identity =
        gents_store::identity::resolve_agent_identity(runtime.runtime().as_ref(), agent).unwrap();
    lifecycle.bind_managed_agent(identity.as_ref()).unwrap();
    lifecycle.reject_admission(reason).await.unwrap();
}

pub const OPERATOR: &str = "did:key:z6MkvDqGT54cXesYGvABpF1UapVNwjCqRcafi4Px6Thv5T3Z";

pub fn fixture_session(node_did: &str, session_id: &str) -> gents_protocol::session::AgentSession {
    gents_protocol::session::AgentSession {
        session_id: session_id.into(),
        node_did: node_did.into(),
        requester_did: Some(OPERATOR.into()),
        agent_did: "worker".into(),
        created_at: "2026-05-20T00:00:00Z".into(),
        closed_at: None,
        archived_at: None,
        archive_revision: 0,
        stopped_at: None,
        title: None,
        tags: Vec::new(),
        provenance: None,
        observation: None,
    }
}

pub fn fixture_job_progress(
    title: &str,
    state: gents_protocol::job::JobState,
    pause_reason: Option<gents_protocol::job::JobPauseReason>,
) -> JobProgress {
    JobProgress {
        title: title.into(),
        state,
        pause_reason,
        phases: Vec::new(),
        active: Vec::new(),
        spawned: 2,
        budget: gents_protocol::job::JobBudget {
            total: 4,
            spent: 2,
            remaining: 2,
        },
        last_event: "seeded".into(),
        last_event_at: None,
        question: None,
        observed_terminal_children: 0,
        revision: 1,
    }
}

pub type HostConnection = crate::host::framing::FrameStream<nuclei::io::DuplexStream>;

pub async fn attach_host(
    host: Arc<crate::host::ClientHost>,
    stop: nuclei::sync::CancellationToken,
) -> (
    HostConnection,
    serde_json::Value,
    nuclei::Task<anyhow::Result<()>>,
) {
    use bytes::Bytes;
    let (client, server) = nuclei::io::duplex(64 * 1024);
    let task = nuclei::spawn(host.serve(server, stop));
    let mut client =
        crate::host::framing::FrameStream::new(client, crate::host::protocol::MAX_FRAME_BYTES);
    client
        .send(Bytes::from(
            serde_json::to_vec(&serde_json::json!({
                "kind": "hello",
                "version": crate::host::protocol::PROTOCOL_VERSION,
            }))
            .unwrap(),
        ))
        .await
        .unwrap();
    let hello: serde_json::Value =
        serde_json::from_slice(&client.next().await.unwrap().unwrap()).unwrap();
    (client, hello, task)
}

pub async fn call_host(
    client: &mut HostConnection,
    id: u64,
    command: serde_json::Value,
) -> serde_json::Value {
    use bytes::Bytes;
    client
        .send(Bytes::from(
            serde_json::to_vec(&serde_json::json!({
                "kind": "call",
                "id": id,
                "command": command,
            }))
            .unwrap(),
        ))
        .await
        .unwrap();
    nuclei::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let frame = client.next().await.unwrap().unwrap();
            let response: serde_json::Value = serde_json::from_slice(&frame).unwrap();
            if response["kind"] == "response" && response["id"] == id {
                return response;
            }
        }
    })
    .await
    .unwrap()
}

pub async fn refresh_request_and_assert_fresh_projection(
    core: &ClientRuntime,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    request_id: &str,
) {
    let projection = core
        .refresh_local_request(node_did, session_id, Some(request_id), None, &[])
        .await
        .expect("refresh request");
    let projection = projection.unwrap_or_else(|| {
        panic!("request {request_id} has no fresh projection for node {node_did}")
    });
    assert_eq!(projection.requester_did.as_deref(), requester_did);
    assert!(
        projection.requests.iter().any(|row| {
            row.node_did.as_deref() == Some(node_did)
                && row.session_id.as_deref() == Some(session_id)
                && row.requester_did.as_deref() == requester_did
                && row.request_id == request_id
        }),
        "fresh request projection omitted {request_id} for node {node_did}"
    );
}

/// A front for a served runtime that answers `GET /status` as a ready
/// `gents serve` daemon of `node_did` does and forwards every other request
/// to the runtime's authenticated DefraDB HTTP: an embedded test runtime has
/// no daemon status route.
pub struct ServingStatusProxy {
    url: String,
    status: Arc<Mutex<serde_json::Value>>,
    asked: Arc<AtomicUsize>,
    failing: Arc<AtomicBool>,
    task: nuclei::Task<()>,
}

impl ServingStatusProxy {
    pub async fn start(upstream_graphql: &str, node_did: &str) -> Self {
        use nuclei::io::{AsyncReadExt, AsyncWriteExt};

        let upstream = url::Url::parse(upstream_graphql)
            .unwrap()
            .socket_addrs(|| None)
            .unwrap()[0];
        let status = serde_json::json!({
            "node_did": node_did,
            "client_authentication": {"kind":"local"},
            gents_protocol::serve_lifecycle::STATUS_LIFECYCLE_FIELD: "ready",
            "request_input_contract_version":
                gents_protocol::request_input::REQUEST_INPUT_CONTRACT_VERSION,
            gents_protocol::goal_control::STATUS_GOAL_STOP_CONTRACT_FIELD:
                gents_protocol::goal_control::GOAL_STOP_CONTRACT_VERSION,
        });
        let status = Arc::new(Mutex::new(status));
        let asked = Arc::new(AtomicUsize::new(0));
        let failing = Arc::new(AtomicBool::new(false));
        let (answer, count, fails) = (status.clone(), asked.clone(), failing.clone());
        let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
        let task = nuclei::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let (answer, count, fails) = (answer.clone(), count.clone(), fails.clone());
                nuclei::spawn(async move {
                    let mut head = Vec::new();
                    let mut byte = [0_u8; 1];
                    while !head.ends_with(b"\r\n") {
                        match client.read(&mut byte).await {
                            Ok(1) => head.push(byte[0]),
                            _ => return,
                        }
                    }
                    if head.starts_with(b"GET /status ") {
                        count.fetch_add(1, Ordering::SeqCst);
                        if fails.load(Ordering::SeqCst) {
                            let _ = client
                                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                            return;
                        }
                        let status = answer.lock().unwrap().to_string();
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{status}",
                            status.len()
                        );
                        let _ = client.write_all(response.as_bytes()).await;
                        return;
                    }
                    // A pooled connection would carry the next status read past
                    // this front.
                    if head.starts_with(b"GET /status?") {
                        head.extend_from_slice(b"connection: close\r\n");
                    }
                    let Ok(mut server) = nuclei::net::TcpStream::connect(upstream).await else {
                        return;
                    };
                    if server.write_all(&head).await.is_err() {
                        return;
                    }
                    let _ = nuclei::io::copy_bidirectional(&mut client, &mut server).await;
                })
                .detach();
            }
        });
        Self {
            url,
            status,
            asked,
            failing,
            task,
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// The request-input version the status gives from now on, or none.
    pub fn set_input_version(&self, version: Option<u64>) {
        self.status.lock().unwrap()["request_input_contract_version"] = version.into();
    }

    /// Whether the public status answers with an error from now on.
    pub fn fail_status(&self, failing: bool) {
        self.failing.store(failing, Ordering::SeqCst);
    }

    /// How often the public status was read.
    pub fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Drop for ServingStatusProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Seeds one plugin job row in `session_id` of a served desktop: the User's
/// request comes through client admission, and the working Agent records the
/// job's tool call, its pin and any closed terminal output as session
/// children, as the tool lifecycle owner persists them. Returns the row's
/// `_docID`.
pub async fn seed_served_job_row(
    served: &ServedDesktop,
    session_id: &str,
    tool_call_id: &str,
    lifecycle_state: &str,
    progress: &JobProgress,
    coded_output: Option<(&str, &str)>,
) -> String {
    use gents_protocol::job::{JobCeiling, JobOrigin, JobPin};
    use gents_protocol::output::rows::output_segment_create_variables;
    use gents_protocol::output::{
        OutputOutcome, OutputSegment, OutputSource, OutputWriter, SegmentRun, SourceClose,
        StreamDeclaration, StreamPayload,
    };

    let request_id = format!("req-{tool_call_id}");
    let request_doc = submit_request(
        &served.core,
        &served.runtime,
        &served.agent,
        session_id,
        &request_id,
    )
    .await;
    let session_doc = served
        .runtime
        .user_access()
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ session_doc_id }} }}"#,
            escape_graphql_string(&request_doc)
        ))
        .await
        .unwrap()["data"]["AgentRequest"][0]["session_doc_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let user = served.core.node_identity().did().to_owned();
    let pin = JobPin {
        script_id: "fixture-script".into(),
        source_digest: "sha256:source".into(),
        origin: JobOrigin::Installed,
        engine_digest: "sha256:engine".into(),
        plugin_ref: "fixture/workflow".into(),
        agent_budget: 4,
        handle: tool_call_id.into(),
        cwd: "/fixture/cwd".into(),
        adopted_at: 1_780_000_000_000,
        args_digest: "sha256:args".into(),
        chain_root_doc_id: String::new(),
        resume_of: None,
        replayed_from: None,
        ceiling_at_pin: JobCeiling {
            targets: vec!["general".into()],
            max_live: 2,
            max_spawns: 8,
            max_messages_per_slot: 4,
            result_bytes: 65_536,
            max_wall_secs: 600,
        },
    };
    let mut call = serde_json::json!({
        "tool_call_key": format!("{session_id}:{tool_call_id}"),
        "request_id": request_id, "request_doc_id": request_doc,
        "session_id": session_id, "session_doc_id": session_doc,
        "node_did": served.node_did(), "requester_did": user,
        "agent_did": served.agent.agent_did,
        "tool_name": "workflow", "tool_call_id": tool_call_id, "message_sequence": 1,
        "await_mode": "background", "status": lifecycle_state,
        "lifecycle_state": lifecycle_state, "started_at": "2026-05-20T00:00:00Z",
        "job_progress": progress,
    });
    if lifecycle_state != "running" {
        call["completed_at"] = "2026-05-20T00:05:00Z".into();
    }
    let segment = coded_output.map(|(code, message)| {
        let payload = serde_json::json!({ "code": code, "message": message }).to_string();
        (payload, request_doc.clone())
    });
    let node_did = served.node_did().to_owned();
    served
        .runtime
        .agent_access(&served.agent)
        .await
        .transact_write("test.served_job_row", |txn| {
            let (call, session_doc, segment, user, node_did) =
                (&call, &session_doc, &segment, &user, &node_did);
            let pin = &pin;
            Box::pin(async move {
                let mut pin = pin.clone();
                let response = txn
                    .execute_with_variables(
                        "mutation($input: AgentToolCallMutationInputArg!) { create_AgentToolCall(input: $input) {_docID} }",
                        &gents_store::test_support::filed_under(call, session_doc),
                    )
                    .await?;
                let row = gents_store::graphql::created_doc_id(&response, "AgentToolCall")?;
                txn.add_resource_relationship("AgentToolCall", &row, "parent", "sessions", session_doc)
                    .await?;
                pin.chain_root_doc_id = row.clone();
                txn.execute_with_variables(
                    &format!(
                        r#"mutation($job_pin: JSON) {{ update_AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}, input: {{ job_pin: $job_pin, has_job_pin: true }}) {{ _docID }} }}"#,
                        escape_graphql_string(&row)
                    ),
                    &serde_json::json!({"job_pin": pin}),
                )
                .await?;
                if let Some((payload, request_doc_id)) = segment {
                    let segment = OutputSegment {
                        node_did: node_did.clone(),
                        requester_did: Some(user.clone()),
                        session_id: call["session_id"].as_str().unwrap().into(),
                        request_doc_id: request_doc_id.clone(),
                        source: OutputSource::ToolCall {
                            tool_call_doc_id: row.clone(),
                        },
                        writer: OutputWriter::ToolExecution {
                            tool_call_doc_id: row.clone(),
                        },
                        ordinal: Some(0),
                        runs: vec![SegmentRun {
                            stream: 0,
                            bytes: payload.len() as u32,
                            declaration: Some(StreamDeclaration {
                                block_index: 0,
                                part_index: 0,
                                payload: StreamPayload::ToolOutput,
                            }),
                        }],
                        stream_bytes_after: None,
                        payload: payload.clone(),
                        close: Some(SourceClose::Closed {
                            outcome: OutputOutcome::Complete,
                            segments: 1,
                            stream_bytes: vec![payload.len() as u64],
                        }),
                        created_at: "2026-05-20T00:05:00Z".into(),
                    };
                    let response = txn
                        .execute_with_variables(
                            gents_protocol::output::rows::CREATE_AGENT_OUTPUT_SEGMENT_MUTATION,
                            &gents_store::test_support::filed_variables_in_txn(
                                txn,
                                "AgentOutputSegment",
                                output_segment_create_variables(&segment)?,
                            )
                            .await,
                        )
                        .await?;
                    let doc =
                        gents_store::graphql::created_doc_id(&response, "AgentOutputSegment")?;
                    txn.add_resource_relationship(
                        "AgentOutputSegment",
                        &doc,
                        "parent",
                        "sessions",
                        session_doc,
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(row)
            })
        })
        .await
        .unwrap()
}

/// Records a plain completed `tool_name` call `tool_call_id` in the served
/// request `request_id`, as the working Agent persists it.
pub async fn seed_served_tool_call(
    served: &ServedDesktop,
    session_id: &str,
    request_id: &str,
    tool_call_id: &str,
    tool_name: &str,
) -> String {
    let request = served
        .runtime
        .user_access()
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ _docID session_doc_id requester_did }} }}"#,
            escape_graphql_string(request_id)
        ))
        .await
        .unwrap()["data"]["AgentRequest"][0]
        .clone();
    let session_doc = request["session_doc_id"].as_str().unwrap().to_owned();
    let call = serde_json::json!({
        "tool_call_key": format!("{session_id}:{tool_call_id}"),
        "request_id": request_id, "request_doc_id": request["_docID"],
        "session_id": session_id, "session_doc_id": session_doc,
        "node_did": served.node_did(), "requester_did": request["requester_did"],
        "agent_did": served.agent.agent_did,
        "tool_name": tool_name, "tool_call_id": tool_call_id, "message_sequence": 1,
        "await_mode": "foreground", "status": "completed", "lifecycle_state": "completed",
        "started_at": "2026-05-20T00:00:00Z", "completed_at": "2026-05-20T00:00:01Z",
    });
    served
        .runtime
        .agent_access(&served.agent)
        .await
        .transact_write("test.served_tool_call", |txn| {
            let (call, session_doc) = (&call, &session_doc);
            Box::pin(async move {
                let response = txn
                    .execute_with_variables(
                        "mutation($input: AgentToolCallMutationInputArg!) { create_AgentToolCall(input: $input) {_docID} }",
                        &gents_store::test_support::filed_under(call, session_doc),
                    )
                    .await?;
                let row = gents_store::graphql::created_doc_id(&response, "AgentToolCall")?;
                txn.add_resource_relationship("AgentToolCall", &row, "parent", "sessions", session_doc)
                    .await?;
                Ok::<_, anyhow::Error>(row)
            })
        })
        .await
        .unwrap()
}
