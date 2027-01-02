//! Each turn's first provider request starts with the previous turn's last
//! request, through the served daemon while background results arrive.

use super::*;
use crate::runtime::agent::daemon::inference::tests::{
    test_agent_with_binding, wake_request_shape,
};
use crate::runtime::agent::daemon::{AgentDaemon, AgentDaemonInit};
use gents_loop::backend_provider::BackendProviderKind;
use gents_loop::provider::completion::CompletionRequest;
use gents_loop::provider::streaming::{RawStreamingChoice, RawStreamingToolCall};
use gents_loop::test_support::fixed_tool::FixedTool;
use gents_loop::test_support::scripted_provider::{Reply, ScriptedProvider};
use gents_protocol::message::ReasoningContent;
use gents_toolcalls::call::lifecycle::admission_fixture::{
    materialize_session_message, publish_accepted_on_claimed_request, AcceptedFixtureCall,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const SETTLE_TOOL: &str = "settle_child";

/// Ends a child turn and settles it, which publishes its notice.
#[derive(Clone)]
struct Children {
    node: Arc<defra_node::Node>,
    runtime: Arc<dyn NodeIdentity>,
    access: ConfigAccess,
    node_did: String,
    request_ids: Arc<Vec<String>>,
}

impl Children {
    async fn settle(&self, child: usize) {
        let signer = self.access.managed_agent_signer().unwrap();
        complete_child_managed_verified(
            &self.node,
            &self.request_ids[child],
            &format!("child-{child} output"),
            &signer,
            self.runtime.clone(),
        )
        .await;
        self.publish_settled().await;
    }

    async fn fail(&self, child: usize) {
        let signer = self.access.managed_agent_signer().unwrap();
        let doc_id = self.doc_id(child).await;
        fail_child_request(
            &self.node,
            self.runtime.clone(),
            &signer,
            &self.access,
            &doc_id,
        )
        .await;
        self.publish_settled().await;
    }

    async fn publish_settled(&self) {
        assert_eq!(
            settle_running_session_message_rows_with_access(
                &self.node,
                &self.access,
                &SessionGoals,
                &self.node_did,
            )
            .await
            .unwrap(),
            1
        );
    }

    async fn doc_id(&self, child: usize) -> String {
        let response = self
            .access
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                escape_graphql_string(&self.request_ids[child]),
            ))
            .await
            .unwrap();
        response["data"]["AgentRequest"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

/// One provider call of the script.
enum Act {
    /// Answers with signed thinking and text.
    Answer,
    /// Answers with enough text to fill most of a small context window.
    LongAnswer,
    /// Settles a child while the turn runs, before its reply.
    SettleThenAnswer(usize),
    /// Answers with signed thinking and a call that settles a child before
    /// its result is published.
    SettleInsideCall(usize),
    Fail,
    /// The backend is unavailable, which parks the request once its retry is
    /// spent.
    Unavailable,
}

fn thinking(label: &str) -> RawStreamingChoice<gents_loop::provider::completion::StreamEnd> {
    RawStreamingChoice::Reasoning {
        id: None,
        content: ReasoningContent::Text {
            text: format!("thinking {label}"),
            signature: Some(format!("signature-{label}")),
        },
    }
}

fn scripted(script: Arc<Mutex<VecDeque<Act>>>, children: Children) -> ScriptedProvider {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    ScriptedProvider::new([])
        .respond_async(move |dispatch| {
            let (script, children, calls) = (script.clone(), children.clone(), calls.clone());
            async move {
                if is_summary(&dispatch.request) {
                    return Reply::text(
                        r#"{"goal": "notices", "completed_work": [], "key_decisions": [], "next_actions": []}"#,
                    );
                }
                if wake_request_shape(&dispatch.request).0 {
                    return Reply::text("title");
                }
                let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let act = script.lock().unwrap().pop_front();
                let reply = |text: String| {
                    Reply::turn(vec![
                        thinking(&call.to_string()),
                        RawStreamingChoice::Message(text),
                        RawStreamingChoice::FinalResponse(Default::default()),
                    ])
                };
                let answer = || reply(format!("answer {call}"));
                match act {
                    Some(Act::Answer) => answer(),
                    Some(Act::LongAnswer) => reply("long answer ".repeat(2_500)),
                    Some(Act::SettleThenAnswer(child)) => {
                        children.settle(child).await;
                        answer()
                    }
                    Some(Act::SettleInsideCall(child)) => Reply::turn(vec![
                        thinking(&call.to_string()),
                        RawStreamingChoice::ToolCall(RawStreamingToolCall::new(
                            format!("call-{call}"),
                            SETTLE_TOOL.into(),
                            serde_json::json!({ "child": child }),
                        )),
                        RawStreamingChoice::FinalResponse(Default::default()),
                    ]),
                    Some(Act::Fail) | None => {
                        Reply::provider_error("400 Bad Request: invalid_request_error")
                    }
                    Some(Act::Unavailable) => Reply::provider_error("HTTP status 503: unavailable"),
                }
            }
        })
        .capturing_claude("scripted")
}

/// A summary call of the reduction, which is no turn of the session.
fn is_summary(request: &CompletionRequest) -> bool {
    serde_json::to_string(&request.chat_history)
        .unwrap()
        .contains("continuation checkpoint as one JSON object")
}

/// A request as its provider blocks, reasoning included.
fn blocks(request: &CompletionRequest) -> Vec<serde_json::Value> {
    serde_json::to_value(&request.chat_history)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| match &message["content"] {
            serde_json::Value::Array(blocks) => blocks
                .iter()
                .map(|block| serde_json::json!({"role": message["role"], "block": block}))
                .collect(),
            content => vec![serde_json::json!({"role": message["role"], "block": content})],
        })
        .collect()
}

struct Served {
    daemon: AgentDaemon,
    model: ScriptedProvider,
    script: Arc<Mutex<VecDeque<Act>>>,
    seen: usize,
    previous: Option<(&'static str, Vec<serde_json::Value>)>,
    broken: Vec<String>,
}

impl Served {
    /// Runs one request and checks that its first provider request extends
    /// the previous turn's last one.
    async fn turn(&mut self, name: &'static str, request: AgentRequest, script: Vec<Act>) {
        *self.script.lock().unwrap() = script.into();
        let (_shutdown, shutdown_rx) = nuclei::sync::watch::channel(false);
        let outcome = self.daemon.process_request(request, shutdown_rx).await;
        let main = self
            .model
            .requests()
            .into_iter()
            .filter(|request| !wake_request_shape(request).0 && !is_summary(request))
            .skip(self.seen)
            .map(|request| blocks(&request))
            .collect::<Vec<_>>();
        self.seen += main.len();
        assert!(
            !main.is_empty(),
            "{name}: no provider request ({outcome:?})"
        );
        assert!(
            self.script.lock().unwrap().is_empty(),
            "{name}: the script was not played out ({outcome:?})"
        );
        if let Some((before, last)) = &self.previous {
            if !main[0].starts_with(last) {
                let at = last
                    .iter()
                    .zip(&main[0])
                    .position(|(old, new)| old != new)
                    .unwrap_or(main[0].len().min(last.len()));
                self.broken.push(format!(
                    "{before} -> {name}: block {at} of {} changed\n  sent: {}\n  now:  {}",
                    last.len(),
                    last[at],
                    main[0].get(at).unwrap_or(&serde_json::Value::Null),
                ));
            }
        }
        self.previous = Some((name, main.last().unwrap().clone()));
    }
}

/// A parked background wake resumes: the daemon parks it once the backend
/// stays unavailable for both attempts.
fn parks() -> Vec<Act> {
    vec![Act::Unavailable, Act::Unavailable]
}

fn settle_tool(
    children: Children,
    output: &'static str,
) -> Arc<Vec<Box<dyn gents_loop::tool::ToolDyn>>> {
    Arc::new(vec![Box::new(
        FixedTool::new(SETTLE_TOOL, output).with_effect(move |args| {
            let children = children.clone();
            async move {
                let args: serde_json::Value = serde_json::from_str(&args).unwrap();
                children
                    .settle(usize::try_from(args["child"].as_u64().unwrap()).unwrap())
                    .await;
            }
        }),
    )])
}

/// One session served by a daemon, with delegated children whose results
/// arrive while it runs.
struct Notices {
    admission: gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmission,
    node: Arc<defra_node::Node>,
    did: String,
    access: ConfigAccess,
    parent: AgentRequestRow,
    children: Children,
    served: Served,
    watcher: gents_session::request::watcher::DefraWatcher,
    woken: Vec<String>,
}

impl Notices {
    async fn new(name: &str, child_count: usize) -> Self {
        let (message, mut owner) =
            published_session_message_with_owner(PublishedAdmissionOptions {
                name: name.into(),
                real_identity: true,
                await_mode: AwaitMode::Background,
                composition: gents_observe::lifecycle_hooks::composition(),
                ..Default::default()
            })
            .await
            .unwrap();
        let admission = message.admission;
        let node = admission.node.clone();
        let did = admission.node_did.clone();
        let access = admission.tool.access().unwrap();
        let signer = access.managed_agent_signer().unwrap();
        install_general_agent(&admission).await;

        let mut request_ids = vec![message.caused_request_id];
        for child in 1..child_count {
            let mut call = publish_accepted_on_claimed_request(
                node.clone(),
                &mut owner,
                &did,
                AcceptedFixtureCall {
                    turn: child + 1,
                    tool_name: gents_protocol::tool_names::AGENT_TOOL_NAME,
                    tool_call_id: &format!("prefix-child-{child}"),
                    arguments: serde_json::json!({"argv": ["new", "general"], "options": {"prompt": "work"}}),
                    await_mode: AwaitMode::Background,
                    start_running: false,
                },
            )
            .await
            .unwrap();
            request_ids.push(
                materialize_session_message(&node, &owner, &mut call, &did, "work")
                    .await
                    .unwrap()
                    .request_id,
            );
        }
        let accepted_header = admission.tool.accepted_header_doc_id().unwrap().to_owned();
        owner
            .terminalize_owned(
                RequestTerminalOutcome::Completed,
                gents_protocol::output::TerminalOutput::Message {
                    message_doc_id: accepted_header,
                },
                None,
            )
            .await
            .unwrap();
        let parent = load_request_row(&access, &owner.request().doc_id).await;
        // Nor may a title request, which a titled session never queues.
        gents_session::session::rename_session_on(
            &admission.client,
            &did,
            parent.requester_did.as_deref().unwrap(),
            parent.session_id.as_deref().unwrap(),
            "notices",
        )
        .await
        .unwrap();

        let children = Children {
            node: node.clone(),
            runtime: admission.runtime.clone(),
            access: access.clone(),
            node_did: did.clone(),
            request_ids: Arc::new(request_ids),
        };
        let escaped_agent = escape_graphql_string(signer.did());
        let binding = admission
            .client
            .execute(&format!(
                r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{escaped_agent}" }} }}, limit: 1) {{ agent_did creation_nonce }} }}"#,
            ))
            .await
            .unwrap();
        let mut config = test_agent_with_binding(
            admission.runtime.clone(),
            serde_json::from_value(binding["data"]["Agent"][0].clone()).unwrap(),
        );
        let tuned = Arc::get_mut(&mut config).unwrap();
        tuned.context_window = 200_000;
        tuned.max_turns = 4;
        tuned.max_request_retries = 2;
        tuned.backend_provider_kind = BackendProviderKind::AnthropicApiKey;
        tuned.completion_retry.retry_interactive_max = Some(1);
        tuned.completion_retry.retry_max_transport = Some(1);

        let script = Arc::new(Mutex::new(VecDeque::new()));
        let model = scripted(script.clone(), children.clone());
        let issuer = gents_loop::rendered_request::transport::replay_issuer_for_destination(
            BackendProviderKind::AnthropicApiKey.as_str(),
            &"https://scripted-provider.invalid/v1/messages"
                .parse()
                .unwrap(),
        );
        let mut daemon = AgentDaemon::new(AgentDaemonInit::for_test(&node, config, model.clone()))
            .unwrap()
            .with_replay_issuer(issuer);
        daemon.provider_family = Some(BackendProviderKind::AnthropicApiKey.as_str().into());
        daemon.loop_tools = settle_tool(children.clone(), "child settled");
        let watcher = gents_session::request::watcher::DefraWatcher::for_agents(
            node.clone(),
            &did,
            vec![Arc::new(signer.clone())],
        )
        .unwrap();
        Self {
            admission,
            node,
            did,
            access,
            parent,
            children,
            served: Served {
                daemon,
                model,
                script,
                seen: 0,
                previous: None,
                broken: Vec::new(),
            },
            watcher,
            woken: Vec::new(),
        }
    }

    async fn user_turn(&self, name: &str) -> AgentRequest {
        let (admission, parent) = (&self.admission, &self.parent);
        let mut create = AgentRequestCreate::base(
            RequestPurpose::Normal,
            name,
            RequestScope::new(
                parent.node_did.as_deref().unwrap(),
                parent.requester_did.as_deref().unwrap(),
                parent.agent_did.as_deref().unwrap(),
                parent.session_id.as_deref().unwrap(),
            ),
            format!("prompt {name}"),
            "interactive",
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            AgentRequestAdmissionRecord::client(admission.requester_identity.did()),
        );
        create.session_doc_id = parent.session_doc_id.clone();
        create.agent_doc_id = parent.agent_doc_id.clone();
        gents_session::request::admission::sign_agent_request_create(
            admission.requester_identity.as_ref(),
            &mut create,
        )
        .await
        .unwrap();
        gents_session::request::lifecycle::submit_client_request(&admission.client, &create)
            .await
            .unwrap();
        let response = self
            .access
            .execute(&format!(
                r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{name}" }} }}) {{ {} }} }}"#,
                gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
            ))
            .await
            .unwrap();
        let row: AgentRequestRow =
            serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
        AgentRequest::try_from(row).unwrap()
    }

    async fn next_wake(&mut self) -> AgentRequest {
        use gents_session::request::watcher::Watcher;
        loop {
            let request = self.watcher.next_request().await.unwrap().unwrap();
            let wake = request.input.queue.as_ref().is_some_and(|queue| {
                queue.source == gents_protocol::request_input::QueueSource::BackgroundCompletion
            });
            if wake && !self.woken.contains(&request.doc_id) {
                self.woken.push(request.doc_id.clone());
                return request;
            }
        }
    }

    /// Elapses a parked request's backend wait and loads it to run again.
    async fn resume(&self, request: &AgentRequest) -> AgentRequest {
        let doc = escape_graphql_string(&request.doc_id);
        let past = escape_graphql_string(
            &(chrono::Utc::now() - chrono::Duration::seconds(1)).to_rfc3339(),
        );
        let wait = self
            .access
            .execute(&format!(
                r#"{{ AgentRequestBackendWait(filter: {{ request_doc_id: {{ _eq: "{doc}" }} }}) {{ _docID }} }}"#,
            ))
            .await
            .unwrap();
        let wait = wait["data"]["AgentRequestBackendWait"][0]["_docID"]
            .as_str()
            .expect("the request parked")
            .to_owned();
        self.access
            .write(
                "test.elapse_backend_wait",
                &format!(
                    r#"mutation {{ update_AgentRequestBackendWait(docID: "{}", input: {{ retry_at: "{past}" }}) {{ _docID }} }}"#,
                    escape_graphql_string(&wait),
                ),
            )
            .await
            .unwrap();
        gents_session::request::admission::load_request_for_admission_test_as(
            &self.node,
            &request.doc_id,
            &request.agent_did,
        )
        .await
        .unwrap()
    }

    /// Recovery retries the failed wake, the session's newest request, once
    /// its backoff has passed.
    async fn redrive_failed_wake(&mut self) -> AgentRequest {
        // Timestamps hold whole seconds here, so age the rows the failed wake
        // shares one with: recaps nothing runs, and turns that ended first.
        let session = escape_graphql_string(self.parent.session_id.as_deref().unwrap());
        for (mutation, filter, input) in [
            (
                "test.retire_unrun_recaps",
                r#"purpose: {_eq: "recap"}"#,
                r#"lifecycle_state: "superseded""#,
            ),
            (
                "test.age_completed_turns",
                r#"lifecycle_state: {_eq: "completed"}"#,
                r#"terminalized_at: "2025-01-01T00:00:00Z""#,
            ),
            (
                "test.elapse_wake_backoff",
                r#"lifecycle_state: {_eq: "failed"}, purpose: {_eq: "normal"}"#,
                r#"terminalized_at: "2026-01-01T00:00:00Z""#,
            ),
        ] {
            self.access
                .write(
                    mutation,
                    &format!(
                        r#"mutation {{ update_AgentRequest(filter: {{session_id: {{_eq: "{session}"}}, {filter}}}, input: {{{input}}}) {{ _docID }} }}"#,
                    ),
                )
                .await
                .unwrap();
        }
        let identity: Arc<dyn NodeIdentity> = Arc::new(self.access.managed_agent_signer().unwrap());
        let redriven = RequestLifecycle::redrive_failed_background_wakeups_with_identities(
            &self.node,
            &self.did,
            std::slice::from_ref(&identity),
        )
        .await
        .unwrap();
        assert_eq!(redriven.redriven, 1, "{redriven:?}");
        self.next_wake().await
    }

    async fn shutdown(self) {
        drop(self.watcher);
        drop(self.served);
        self.node.shutdown().await.unwrap();
        std::fs::remove_dir_all(&self.admission.path).unwrap();
    }
}

#[nuclei::test]
async fn every_turn_extends_the_previous_turns_last_provider_request() {
    let mut session = Notices::new("notice-prefix", 7).await;

    // A notice between a call and its result, and one before the final reply.
    let first = session.user_turn("user-1").await;
    session
        .served
        .turn(
            "user-1",
            first,
            vec![Act::SettleInsideCall(0), Act::SettleThenAnswer(1)],
        )
        .await;
    // Both are answered at once, and one more arrives during the wake.
    let wake = session.next_wake().await;
    session
        .served
        .turn("wake-1", wake, vec![Act::SettleThenAnswer(2)])
        .await;
    let wake = session.next_wake().await;
    session.served.turn("wake-2", wake, vec![Act::Answer]).await;
    let second = session.user_turn("user-2").await;
    // A notice before the final reply, with no call in its turn.
    session
        .served
        .turn("user-2", second, vec![Act::SettleThenAnswer(5)])
        .await;

    // A wake parks while its backend is unavailable, then resumes.
    session.children.fail(3).await;
    let wake = session.next_wake().await;
    session
        .served
        .turn("parked-wake", wake.clone(), parks())
        .await;
    // What became of its child moves on while it is parked, as the rendering of
    // it does across an upgrade: the stored rows are sent, not rendered again.
    bind_caused_goal(
        &session.access,
        &session.did,
        &session.children.doc_id(3).await,
        GoalStatus::Blocked,
    )
    .await;
    let resumed = session.resume(&wake).await;
    session
        .served
        .turn("resumed-wake", resumed, vec![Act::Answer])
        .await;

    // The children behind delivered notices move on.
    let access = session.access.clone();
    let superseded = session.children.doc_id(0).await;
    access
        .write(
            "test.supersede_child",
            &format!(
                r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "superseded", superseded_by_request: "replacement" }}) {{ _docID }} }}"#,
                escape_graphql_string(&superseded),
            ),
        )
        .await
        .unwrap();
    bind_caused_goal(
        &access,
        &session.did,
        &session.children.doc_id(1).await,
        GoalStatus::Complete,
    )
    .await;
    let failed = load_request_row(&access, &session.children.doc_id(3).await).await;
    let signer = access.managed_agent_signer().unwrap();
    create_signed_child_retry(&access, &signer, &failed, "prefix-child-retry", 1).await;
    let third = session.user_turn("user-3").await;
    session
        .served
        .turn("user-3", third, vec![Act::Answer])
        .await;

    // A wake fails, and its retry parks and resumes.
    session.children.settle(4).await;
    let wake = session.next_wake().await;
    session
        .served
        .turn("failed-wake", wake, vec![Act::Fail])
        .await;
    let retry = session.redrive_failed_wake().await;
    session
        .served
        .turn("parked-retried-wake", retry.clone(), parks())
        .await;
    bind_caused_goal(
        &session.access,
        &session.did,
        &session.children.doc_id(4).await,
        GoalStatus::Blocked,
    )
    .await;
    let resumed = session.resume(&retry).await;
    session
        .served
        .turn("retried-wake", resumed, vec![Act::Answer])
        .await;
    let fourth = session.user_turn("user-4").await;
    session
        .served
        .turn("user-4", fourth.clone(), vec![Act::Answer])
        .await;

    // A user turn is the first to send a notice: its own context states it.
    // Queued before the result arrives, it runs ahead of the result's wake.
    let fifth = session.user_turn("user-5").await;
    let sixth = session.user_turn("user-6").await;
    bind_caused_goal(
        &access,
        &session.did,
        &session.children.doc_id(6).await,
        GoalStatus::Blocked,
    )
    .await;
    session.children.settle(6).await;
    let blocked = |sent: &[serde_json::Value]| {
        serde_json::to_string(sent)
            .unwrap()
            .matches("goal_blocked")
            .count()
    };
    let stated = blocked(&session.served.previous.as_ref().unwrap().1);
    session
        .served
        .turn("user-5", fifth, vec![Act::Answer])
        .await;
    let sent = &session.served.previous.as_ref().unwrap().1;
    assert_eq!(
        blocked(sent),
        stated + 1,
        "the first turn to send a notice states what became of its child: {sent:?}"
    );
    session
        .served
        .turn("user-6", sixth, vec![Act::Answer])
        .await;

    assert!(
        session.served.broken.is_empty(),
        "{}",
        session.served.broken.join("\n")
    );
    let last = serde_json::to_string(&session.served.previous.as_ref().unwrap().1).unwrap();
    for child in [0, 1, 2, 4, 5, 6] {
        assert_eq!(
            last.matches(&format!("child-{child} output")).count(),
            1,
            "child-{child} is reported once"
        );
    }
    assert!(
        last.contains("signature-0") && last.contains("call-0"),
        "the first turn's thinking and call survive: {last}"
    );

    // A cursor through the answer a notice now stands after keeps the notice.
    let node = session.node.clone();
    let history = load_history_past(&node, &fourth, None).await;
    let notice = history
        .iter()
        .position(|row| {
            serde_json::to_string(&row.message)
                .unwrap()
                .contains("child-5 output")
        })
        .unwrap();
    let through_answer = history[notice - 1].sequence;
    assert!(through_answer > history[notice].sequence);
    let kept = load_history_past(&node, &fourth, Some(through_answer)).await;
    assert_eq!(kept[0].document_id, history[notice].document_id);

    // A fork holds the same history, its headers keyed by sequence. It is
    // taken from an idle session, so the wake still queued is retired.
    access
        .write(
            "test.retire_queued_wake",
            &format!(
                r#"mutation {{ update_AgentRequest(filter: {{session_id: {{_eq: "{}"}}, lifecycle_state: {{_eq: "pending"}}}}, input: {{lifecycle_state: "superseded"}}) {{ _docID }} }}"#,
                escape_graphql_string(&fourth.session_id),
            ),
        )
        .await
        .unwrap();
    let fork = gents_session::session::fork_on(
        &session.admission.client,
        gents_session::session::ForkParams {
            source_session_id: &fourth.session_id,
            boundary: gents_session::session::ForkBoundary::BeforeMessageKey(
                &gents_protocol::output::rows::authored_message_key(&fourth.doc_id, "prompt"),
            ),
            caller_node_did: &session.did,
            caller_requester_did: fourth.requester_did.as_deref(),
            target_agent_did: None,
        },
    )
    .await
    .unwrap();
    let mut forked = fourth.clone();
    forked.session_id = fork.session_id;
    let past = load_history_past(&node, &forked, Some(through_answer)).await;
    let first =
        serde_json::to_string(&past.first().expect("rows past the cursor").message).unwrap();
    assert!(
        first.contains("child-5 output"),
        "the fork keeps the notice its cursor holds: {first}"
    );
    session.shutdown().await;
}

async fn load_history_past(
    node: &Arc<defra_node::Node>,
    request: &AgentRequest,
    cursor: Option<u32>,
) -> Vec<gents_session::session::SequencedMessage> {
    gents_session::session::load_sequenced_history_for_request(
        node,
        request,
        None,
        cursor,
        gents_loop::provider_input::ProviderInputProfile::ClaudeMessages,
        false,
    )
    .await
    .unwrap()
}

/// A split right after a notice that moved past a turn has no session cursor:
/// one through the answer would load that notice again. The reduction takes a
/// split the cursor can express, so its summary is kept.
#[nuclei::test]
async fn a_compaction_split_right_after_a_moved_notice_is_stored() {
    let mut session = Notices::new("notice-split", 1).await;
    // Two long turns: over a small window, yet each fits a summary call.
    let opening = session.user_turn("user-0").await;
    session
        .served
        .turn("user-0", opening, vec![Act::LongAnswer])
        .await;
    let first = session.user_turn("user-1").await;
    session
        .served
        .turn(
            "user-1",
            first,
            vec![Act::SettleInsideCall(0), Act::LongAnswer],
        )
        .await;
    let wake = session.next_wake().await;
    session.served.turn("wake-1", wake, vec![Act::Answer]).await;

    let second = session.user_turn("user-2").await;
    let history = load_history_past(&session.node, &second, None).await;
    let notice = history
        .iter()
        .position(|row| {
            serde_json::to_string(&row.message)
                .unwrap()
                .contains("child-0 output")
        })
        .unwrap();
    assert!(history[notice].sequence < history[notice - 1].sequence);
    let counter = gents_loop::provider_input::ProviderInputCounter::new(
        BackendProviderKind::AnthropicApiKey,
        gents_loop::openai_wire::OpenAiWireApi::ChatCompletions,
        "scripted",
    );
    let estimate = |from: usize| {
        let messages = history[from..]
            .iter()
            .map(|row| row.message.clone())
            .collect::<Vec<_>>();
        counter.estimate_message_request(&messages).unwrap()
    };
    // Keeping just what follows the notice puts the raw split right behind it.
    session.served.daemon.compaction_options.keep_recent_tokens =
        (estimate(notice) + estimate(notice + 1)) / 2;
    Arc::make_mut(&mut session.served.daemon.agent_config).context_window = 30_000;
    // The reduction replaces the prefix, so this turn extends nothing.
    session.served.previous = None;
    session
        .served
        .turn("user-2", second, vec![Act::Answer])
        .await;
    let stored = session
        .access
        .execute(&format!(
            r#"{{ CompactionEntry(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ compacted_through_sequence }} }}"#,
            escape_graphql_string(session.parent.session_id.as_deref().unwrap()),
        ))
        .await
        .unwrap();
    let cursor = stored["data"]["CompactionEntry"][0]["compacted_through_sequence"]
        .as_u64()
        .expect("the summary is stored with a cursor");
    assert!(
        cursor >= u64::from(history[notice - 1].sequence),
        "{stored}"
    );

    Arc::make_mut(&mut session.served.daemon.agent_config).context_window = 200_000;
    let third = session.user_turn("user-3").await;
    session
        .served
        .turn("user-3", third, vec![Act::Answer])
        .await;
    assert!(
        session.served.broken.is_empty(),
        "{}",
        session.served.broken.join("\n")
    );
    session.shutdown().await;
}

/// A notice published inside a call stands behind its turn's rows and holds an
/// older sequence than the call's result, so a cursor through it would cover
/// the call alone.
#[nuclei::test]
async fn a_prune_cursor_at_a_moved_notice_keeps_the_call_with_its_result() {
    use gents_protocol::message::{AssistantContent, Message, UserContent};
    let mut session = Notices::new("notice-prune", 2).await;
    // Each result alone clears the reclaim floor.
    session.served.daemon.loop_tools =
        settle_tool(session.children.clone(), "settled ".repeat(1_024).leak());
    // Queued before any result arrives, each runs ahead of the results' wakes.
    let first = session.user_turn("user-1").await;
    let second = session.user_turn("user-2").await;
    let third = session.user_turn("user-3").await;
    for (name, child, request) in [("user-1", 0, first), ("user-2", 1, second)] {
        session
            .served
            .turn(
                name,
                request,
                vec![Act::SettleInsideCall(child), Act::Answer],
            )
            .await;
    }

    let config = Arc::make_mut(&mut session.served.daemon.agent_config);
    // A model the session has not called holds no warm prefix.
    config.model_name = "uncached".into();
    config.compaction = Some(gents_documents::CompactionConfig {
        compaction_id: "prune".into(),
        node_did: session.did.clone(),
        display_name: None,
        strategy: Default::default(),
        threshold: None,
        keep_recent_tokens: Some(0),
        tool_result_max_chars: None,
        summary_max_output_tokens: None,
        summary_file_list_max: None,
        inference_profile_id: None,
        prune_mode: gents_loop::compaction::PruningMode::CacheTtl,
        prune_cache_ttl_seconds: None,
        tags: Vec::new(),
    });
    // The prune stubs earlier results, so this turn extends nothing.
    session.served.previous = None;
    session
        .served
        .turn("user-3", third.clone(), vec![Act::Answer])
        .await;

    let stored = session
        .access
        .execute(&format!(
            r#"{{ PruneEntry(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ pruned_through_sequence }} }}"#,
            escape_graphql_string(session.parent.session_id.as_deref().unwrap()),
        ))
        .await
        .unwrap();
    let cursor = stored["data"]["PruneEntry"][0]["pruned_through_sequence"]
        .as_u64()
        .expect("the turn stored a prune cursor");
    let history = load_history_past(&session.node, &third, None).await;
    let mut calls = std::collections::BTreeMap::new();
    let mut split = Vec::new();
    for row in &history {
        let covered = u64::from(row.sequence) <= cursor;
        match &row.message {
            Message::Assistant { content, .. } => {
                for item in content {
                    if let AssistantContent::ToolCall(call) = item {
                        calls.insert(call.id.clone(), covered);
                    }
                }
            }
            Message::User { content } => {
                for item in content {
                    if let UserContent::ToolResult(result) = item {
                        if calls[&result.id] != covered {
                            split.push(result.id.clone());
                        }
                    }
                }
            }
            Message::System { .. } => {}
        }
    }
    assert!(calls.len() >= 2, "both turns called: {calls:?}");
    assert!(
        split.is_empty(),
        "the cursor at {cursor} splits {split:?} from their calls"
    );
    session.shutdown().await;
}

/// The cursor's notice lies behind more of its turn's rows than one page of
/// the search for it reads.
#[nuclei::test]
async fn a_held_notice_is_found_past_a_long_turn() {
    let session = Notices::new("notice-long-turn", 1).await;
    let request = session.user_turn("user-1").await;
    let signer = session.access.managed_agent_signer().unwrap();
    let verifier = gents_session::request::admission::AgentRequestAdmissionVerifier::new(
        session.node.clone(),
        session.admission.runtime.clone(),
        gents_store::test_support::no_enrollment_authority(),
    );
    let (request, admission) = verifier
        .verify_fresh_for_claim_with_identity(&request, &signer)
        .await
        .unwrap();
    let mut lifecycle = RequestLifecycle::new_with_execution_binding(
        session.node.clone(),
        request,
        60,
        ExecutionOrigin::Interactive,
        "notice-test-backend",
    );
    lifecycle.bind_managed_agent(&signer).unwrap();
    lifecycle.set_client_claim_admission(admission);
    assert_eq!(
        lifecycle.claim_with_identity().await.unwrap(),
        ClaimOutcome::Claimed
    );
    let writer = gents_session::request::streaming::DefraStreamWriter::new_for_lifecycle(
        session.node.clone(),
        &lifecycle,
        std::time::Duration::ZERO,
    )
    .unwrap();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
    for row in 0..300 {
        writer
            .publish_authored_message(
                &lifecycle,
                &format!("input:{row}"),
                &gents_protocol::message::Message::user(format!("row {row}")),
            )
            .await
            .unwrap();
        if row == 0 {
            session.children.settle(0).await;
        }
    }
    lifecycle
        .terminalize_owned(
            RequestTerminalOutcome::Completed,
            gents_protocol::output::TerminalOutput::NoMessage,
            None,
        )
        .await
        .unwrap();

    let next = session.user_turn("user-2").await;
    let history = load_history_past(&session.node, &next, None).await;
    let cursor = history.iter().map(|row| row.sequence).max().unwrap();
    let kept = load_history_past(&session.node, &next, Some(cursor)).await;
    assert_eq!(kept.len(), 1, "only the notice is held");
    assert!(kept[0].completion_notice.is_some());
    session.shutdown().await;
}
