//! `agent read` addressed by a request id alone, through the hook that runs
//! the model's `agent` calls: the id resolves to its one owning session on
//! this node among the caller's own requests, and every id that cannot be
//! read that way gets the same answer.

use super::*;
use gents_plugin_exec::test_support::enable_agents_tools_with_access;
use gents_store::config_client::ConfigAccess;

struct Parent {
    home: gents_session::test_support::AgentHome,
    hook: DefraSessionHook,
    session: String,
    signer: gents_store::identity::ManagedAgentSigner,
    calls: AtomicU64,
}

impl Parent {
    async fn start(name: &str) -> Self {
        let home = gents_session::test_support::AgentHome::start(name).await;
        let did = home.node_did().to_owned();
        let session = format!("session-{}", uuid::Uuid::new_v4());
        let claimed =
            gents_session::test_support::ClaimedRequest::client_signed(&home, &home.binding)
                .ids("parent-request", &session)
                .drive(gents_session::test_support::Stage::Claimed)
                .await;
        let signer = claimed.lifecycle.managed_agent_signer().unwrap();
        let hook = DefraSessionHook::resume_with_actor_policy(
            home.node.clone(),
            &session,
            &did,
            Some(home.user.did()),
            home.agent_did().parse().unwrap(),
            FailurePolicy::default(),
        )
        .await
        .unwrap()
        .with_managed_identity(home.agent_identity.as_ref())
        .unwrap();
        enable_agents_tools_with_access(&home.user_access, &did, home.agent_did()).await;
        bind_claimed_hook_request(&hook, claimed.lifecycle).await;
        hook.on_completion_call(&user_text_message("start agents"), &[])
            .await;
        Self {
            home,
            hook,
            session,
            signer,
            calls: AtomicU64::new(0),
        }
    }

    fn access(&self) -> ConfigAccess {
        self.hook.actor_access().unwrap()
    }

    /// Runs one `agent` call through the hook and returns its result.
    async fn agent(&self, args: serde_json::Value) -> serde_json::Value {
        let call_id = format!("agent-call-{}", self.calls.fetch_add(1, Ordering::Relaxed));
        let args = args.to_string();
        let tool_name = gents_protocol::tool_names::AGENT_TOOL_NAME;
        accept_hook_tool_call(&self.hook, &call_id, tool_name, &args, None).await;
        let action = self
            .hook
            .on_tool_call(
                tool_name,
                None,
                &call_id,
                &args,
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await;
        let ToolCallHookAction::Skip { reason } = action else {
            panic!("{args}: the agent call is answered in place; action={action:?}");
        };
        serde_json::from_str(&reason).unwrap_or_else(|_| panic!("{args}: {reason}"))
    }

    async fn read(&self, options: serde_json::Value) -> serde_json::Value {
        self.agent(json!({"argv": ["read"], "options": options}))
            .await
    }

    async fn read_session(&self, session: &str, options: serde_json::Value) -> serde_json::Value {
        self.agent(json!({"argv": ["read", session], "options": options}))
            .await
    }

    /// A session row this Agent owns and requested, so it may message it.
    async fn own_session(&self, session_id: &str) {
        let node_did = self.home.node_did().to_owned();
        let agent_did = self.home.agent_did().to_owned();
        let session_id = session_id.to_owned();
        self.access()
            .transact_write("test.read_by_request_id.session", move |txn| {
                let node_did = node_did.clone();
                let agent_did = agent_did.clone();
                let session_id = session_id.clone();
                Box::pin(async move {
                    gents_session::session::ensure_session_in_txn(
                        txn,
                        gents_session::session::NewAgentSession {
                            session_id: &session_id,
                            node_did: &node_did,
                            agent_did: &agent_did,
                            requester_did: Some(&agent_did),
                            title: None,
                            provenance: None,
                            created_at: "2026-11-04T00:00:00Z",
                        },
                    )
                    .await
                })
            })
            .await
            .unwrap();
    }

    /// A request row whose requester is this Agent, signed by it. Returns
    /// the row's document id.
    async fn own_request(
        &self,
        request_id: &str,
        session_id: &str,
        retry_of: Option<(&str, &str)>,
    ) -> String {
        let agent_did = self.home.agent_did();
        // Distinct content keeps each row its own document, even when two
        // rows share a request id.
        let content = format!("work {}", self.calls.fetch_add(1, Ordering::Relaxed));
        let mut create = gents_protocol::request_admission::AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            request_id,
            gents_protocol::request_admission::RequestScope::new(
                self.home.node_did(),
                agent_did,
                agent_did,
                session_id,
            ),
            &content,
            "interactive",
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(agent_did),
        );
        if let Some((parent_id, parent_doc_id)) = retry_of {
            create.retry_parent_request = Some(parent_id.to_owned());
            create.retry_parent_request_doc_id = Some(parent_doc_id.to_owned());
            create.retry_root_request = Some(parent_id.to_owned());
            create.retry_key = Some(format!("retry:doc:{parent_doc_id}"));
        }
        gents_session::request::admission::sign_agent_request_create(&self.signer, &mut create)
            .await
            .unwrap();
        let created = self
            .access()
            .write(
                "test.read_by_request_id.request",
                &gents_store::test_support::filed_rows_as(
                    &self.access(),
                    &create.graphql_mutation().unwrap(),
                )
                .await,
            )
            .await
            .unwrap();
        gents_store::graphql::created_doc_id(&created, "AgentRequest").unwrap()
    }

    async fn force_state(&self, doc_id: &str, state: &str) {
        self.access()
            .write(
                "test.read_by_request_id.force_state",
                &format!(
                    r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "{}" }}) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(doc_id),
                    gents_store::graphql::escape_graphql_string(state),
                ),
            )
            .await
            .unwrap();
    }

    /// Starts a child with `agent new`, lets it reply, and returns its
    /// receipt's `(session_id, request_id)`.
    async fn child(&self, reply: &str) -> (String, String) {
        let receipt = self
            .agent(json!({"argv": ["new", "general"], "options": {"prompt": "work"}}))
            .await;
        assert_eq!(receipt["ok"], true, "{receipt}");
        let session_id = receipt["session_id"].as_str().unwrap().to_owned();
        let request_id = receipt["request_id"].as_str().unwrap().to_owned();
        crate::call::lifecycle::admission_fixture::complete_child_managed_verified(
            &self.home.node,
            &request_id,
            reply,
            &self.signer,
            self.home.node_identity.clone(),
        )
        .await;
        (session_id, request_id)
    }

    async fn shutdown(self) {
        self.home
            .node
            .shutdown()
            .await
            .expect("shut down test node");
    }
}

/// The answer fields that must not depend on why an id was refused. Only
/// `requested_tool_name` differs: it echoes the id the caller sent.
fn refusal(payload: &serde_json::Value) -> serde_json::Value {
    let mut payload = payload.clone();
    payload
        .as_object_mut()
        .unwrap()
        .remove("requested_tool_name");
    payload
}

#[nuclei::test]
async fn read_by_request_id_alone_returns_the_same_result_as_with_its_session() {
    let parent = Parent::start("read-by-request-id").await;
    let (child_session, child_request) = parent.child("child reply").await;

    let both = parent
        .read_session(&child_session, json!({"request_id": child_request}))
        .await;
    let alone = parent.read(json!({"request_id": child_request})).await;
    assert_eq!(alone["ok"], true, "{alone}");
    assert_eq!(alone["session_id"], child_session.as_str());
    assert_eq!(alone["request"]["request_id"], child_request.as_str());
    assert_eq!(
        alone["messages"]["items"][0]["text"], "child reply",
        "{alone}"
    );
    assert_eq!(alone, both, "the id-only read is the exact-session read");

    let mut both = parent
        .read_session(
            &child_session,
            json!({"request_id": child_request, "view": "status"}),
        )
        .await;
    let mut alone = parent
        .read(json!({"request_id": child_request, "view": "status"}))
        .await;
    assert_eq!(alone["ok"], true, "{alone}");
    assert_eq!(alone["view"], "status");
    for result in [&mut both, &mut alone] {
        result
            .as_object_mut()
            .unwrap()
            .remove("observation_started_at")
            .expect("status reads carry their start time");
    }
    assert_eq!(alone, both);
    parent.shutdown().await;
}

#[nuclei::test]
async fn request_ids_that_cannot_be_read_alone_share_one_answer() {
    let parent = Parent::start("read-by-request-id-refusals").await;
    let (child_session, _) = parent.child("child reply").await;

    // Owned by another requester: the user who started the parent asks for
    // work in a session of its own. The row exists on this node, but its
    // requester is not the parent Agent.
    let user_session = format!("user-session-{}", uuid::Uuid::new_v4());
    gents_session::test_support::ClaimedRequest::client_signed(&parent.home, &parent.home.binding)
        .ids("user-request", &user_session)
        .drive(gents_session::test_support::Stage::Submitted)
        .await;
    // A request of the calling session itself, under both requesters: the
    // user's opening request and one the parent Agent requested.
    parent
        .own_request("own-session-request", &parent.session, None)
        .await;
    // A request whose session is not messageable: its session row is gone,
    // so the send-target checks refuse it.
    parent
        .own_request("orphan-request", "orphan-session", None)
        .await;
    parent
        .home
        .user_access
        .transact_write("test.read_by_request_id.orphan_session", |txn| {
            Box::pin(async move {
                let held = txn
                    .execute(
                        r#"{ AgentSession(filter: { session_id: { _eq: "orphan-session" } }) { _docID } }"#,
                    )
                    .await?;
                let session = held["data"]["AgentSession"][0]["_docID"].as_str().unwrap();
                txn.delete_session_for_native_fixture(session).await
            })
        })
        .await
        .unwrap();

    let unknown = parent.read(json!({"request_id": "no-such-request"})).await;
    assert_eq!(unknown["ok"], false, "{unknown}");
    assert_eq!(unknown["failure_class"], "tool_not_allowed");
    assert_eq!(unknown["path"], "/request_id");
    assert_eq!(
        unknown["message"],
        gents_session::session::message::REQUEST_NOT_READABLE
    );
    assert_eq!(unknown["requested_tool_name"], "no-such-request");
    for request_id in [
        "user-request",
        "parent-request",
        "own-session-request",
        "orphan-request",
    ] {
        let refused = parent.read(json!({"request_id": request_id})).await;
        assert_eq!(refused["requested_tool_name"], request_id, "{refused}");
        assert_eq!(
            refusal(&refused),
            refusal(&unknown),
            "{request_id} is answered exactly like an unknown id"
        );
        let status = parent
            .read(json!({"request_id": request_id, "view": "status"}))
            .await;
        assert_eq!(refusal(&status), refusal(&unknown), "{request_id} status");
    }

    // The same id held by two requesters: the caller resolves only its own.
    let shared_user_session = format!("user-session-{}", uuid::Uuid::new_v4());
    gents_session::test_support::ClaimedRequest::client_signed(&parent.home, &parent.home.binding)
        .ids("shared-request", &shared_user_session)
        .drive(gents_session::test_support::Stage::Submitted)
        .await;
    let before_own = parent.read(json!({"request_id": "shared-request"})).await;
    assert_eq!(refusal(&before_own), refusal(&unknown), "{before_own}");
    parent.own_session("shared-own-session").await;
    parent
        .own_request("shared-request", "shared-own-session", None)
        .await;
    let shared = parent.read(json!({"request_id": "shared-request"})).await;
    assert_eq!(shared["ok"], true, "{shared}");
    assert_eq!(shared["session_id"], "shared-own-session");
    assert_eq!(shared["request"]["request_id"], "shared-request");

    // One requester holding one id twice fails closed.
    parent.own_session("twice-session").await;
    parent
        .own_request("twice-request", "twice-session", None)
        .await;
    parent
        .own_request("twice-request", "twice-session", None)
        .await;
    let twice = parent.read(json!({"request_id": "twice-request"})).await;
    assert_eq!(twice["ok"], false, "{twice}");
    assert_eq!(twice["failure_class"], "invalid_tool_arguments");
    assert_eq!(twice["path"], "/request_id");
    assert_eq!(
        twice["message"],
        gents_session::session::message::REQUEST_AMBIGUOUS
    );

    // Recent pages and cursors stay bound to a named session.
    let recent = parent
        .read(json!({"request_id": "shared-request", "view": "recent"}))
        .await;
    assert_eq!(
        recent["failure_class"], "invalid_tool_arguments",
        "{recent}"
    );
    assert_eq!(
        recent["message"],
        "view=recent and cursor require session_id"
    );

    // Today's session-addressed refusals are unchanged.
    let own = parent.read_session(&parent.session, json!({})).await;
    assert_eq!(own["failure_class"], "invalid_tool_arguments", "{own}");
    assert_eq!(own["path"], "/session_id");
    let missing = parent.read_session("no-such-session", json!({})).await;
    assert_eq!(missing["failure_class"], "tool_not_allowed", "{missing}");
    assert_eq!(missing["path"], "/session_id");
    assert!(missing["message"]
        .as_str()
        .unwrap()
        .starts_with("session is not messageable"));
    assert_eq!(
        parent.read_session(&child_session, json!({})).await["ok"],
        true
    );
    parent.shutdown().await;
}

#[nuclei::test]
async fn a_request_of_another_session_is_not_read_through_a_named_session() {
    let parent = Parent::start("read-by-request-id-mismatch").await;
    let (child_session, _) = parent.child("child reply").await;
    let (_, other_request) = parent.child("other child secret").await;

    let mismatched = parent
        .read_session(&child_session, json!({"request_id": other_request}))
        .await;
    assert_eq!(
        mismatched,
        json!({
            "ok": true,
            "session_id": child_session,
            "stopped_at": null,
            "view": "last",
            "request": null,
            "messages": {"items": [], "next_cursor": null}
        }),
        "the named session wins; nothing is read from the request's own session"
    );
    assert!(!mismatched.to_string().contains("other child secret"));
    parent.shutdown().await;
}

#[nuclei::test]
async fn a_retried_request_id_reads_its_own_row_not_the_successor() {
    let parent = Parent::start("read-by-request-id-retry").await;
    parent.own_session("retry-session").await;
    let failed = parent
        .own_request("retry-parent", "retry-session", None)
        .await;
    parent.force_state(&failed, "failed").await;
    parent
        .own_request(
            "retry-successor",
            "retry-session",
            Some(("retry-parent", &failed)),
        )
        .await;

    let old = parent.read(json!({"request_id": "retry-parent"})).await;
    assert_eq!(old["ok"], true, "{old}");
    assert_eq!(old["session_id"], "retry-session");
    assert_eq!(old["request"]["request_id"], "retry-parent");
    assert_eq!(old["request"]["lifecycle_state"], "failed");
    let successor = parent.read(json!({"request_id": "retry-successor"})).await;
    assert_eq!(successor["request"]["request_id"], "retry-successor");
    assert_eq!(successor["request"]["lifecycle_state"], "pending");

    // A queued request folded into a later one is left `superseded`; its id
    // still reads that row as it is.
    let folded = parent
        .own_request("folded-request", "retry-session", None)
        .await;
    parent.force_state(&folded, "superseded").await;
    let folded = parent.read(json!({"request_id": "folded-request"})).await;
    assert_eq!(
        folded["request"]["request_id"], "folded-request",
        "{folded}"
    );
    assert_eq!(folded["request"]["lifecycle_state"], "superseded");
    parent.shutdown().await;
}

#[nuclei::test]
async fn live_agent_new_refusal_for_unconfigured_target_includes_wiring_hint() {
    let parent = Parent::start("agent-new-target-wiring-hint").await;
    let refused = parent
        .agent(json!({"argv": ["new", "missing-worker"], "options": {"prompt": "hi"}}))
        .await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["failure_class"], "tool_not_allowed", "{refused}");
    assert_eq!(
        refused["message"],
        gents_session::session::message::disallowed_agent_target_message("missing-worker"),
        "{refused}"
    );
    parent.shutdown().await;
}
