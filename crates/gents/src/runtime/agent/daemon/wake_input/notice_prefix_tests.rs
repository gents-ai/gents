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
    /// Settles a child while the turn runs, before its reply.
    SettleThenAnswer(usize),
    /// Answers with signed thinking and a call that settles a child before
    /// its result is published.
    SettleInsideCall(usize),
    Fail,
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
                if wake_request_shape(&dispatch.request).0 {
                    return Reply::text("title");
                }
                let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let act = script.lock().unwrap().pop_front();
                let answer = || {
                    Reply::turn(vec![
                        thinking(&call.to_string()),
                        RawStreamingChoice::Message(format!("answer {call}")),
                        RawStreamingChoice::FinalResponse(Default::default()),
                    ])
                };
                match act {
                    Some(Act::Answer) => answer(),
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
                }
            }
        })
        .capturing_claude("scripted")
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
            .filter(|request| !wake_request_shape(request).0)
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

async fn next_wake(
    watcher: &mut gents_session::request::watcher::DefraWatcher,
    done: &mut Vec<String>,
) -> AgentRequest {
    use gents_session::request::watcher::Watcher;
    loop {
        let request = watcher.next_request().await.unwrap().unwrap();
        let wake = request.input.queue.as_ref().is_some_and(|queue| {
            queue.source == gents_protocol::request_input::QueueSource::BackgroundCompletion
        });
        if wake && !done.contains(&request.doc_id) {
            done.push(request.doc_id.clone());
            return request;
        }
    }
}

#[nuclei::test]
async fn every_turn_extends_the_previous_turns_last_provider_request() {
    let (message, mut owner) = published_session_message_with_owner(PublishedAdmissionOptions {
        name: "notice-prefix".into(),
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
    for child in 1..6_usize {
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
    let settling = children.clone();
    daemon.loop_tools = Arc::new(vec![Box::new(
        FixedTool::new(SETTLE_TOOL, "child settled").with_effect(move |args| {
            let children = settling.clone();
            async move {
                let args: serde_json::Value = serde_json::from_str(&args).unwrap();
                children
                    .settle(usize::try_from(args["child"].as_u64().unwrap()).unwrap())
                    .await;
            }
        }),
    )]);
    let mut served = Served {
        daemon,
        model,
        script,
        seen: 0,
        previous: None,
        broken: Vec::new(),
    };
    let mut watcher = gents_session::request::watcher::DefraWatcher::for_agents(
        node.clone(),
        &did,
        vec![Arc::new(signer.clone())],
    )
    .unwrap();
    let mut woken = Vec::new();

    let user_turn = |name: &'static str| {
        let (admission, access, parent) = (&admission, &access, &parent);
        async move {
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
            let response = access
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
    };

    // A notice between a call and its result, and one before the final reply.
    let first = user_turn("user-1").await;
    served
        .turn(
            "user-1",
            first,
            vec![Act::SettleInsideCall(0), Act::SettleThenAnswer(1)],
        )
        .await;
    // Both are answered at once, and one more arrives during the wake.
    let wake = next_wake(&mut watcher, &mut woken).await;
    served
        .turn("wake-1", wake, vec![Act::SettleThenAnswer(2)])
        .await;
    let wake = next_wake(&mut watcher, &mut woken).await;
    served.turn("wake-2", wake, vec![Act::Answer]).await;
    let second = user_turn("user-2").await;
    // A notice before the final reply, with no call in its turn.
    served
        .turn("user-2", second, vec![Act::SettleThenAnswer(5)])
        .await;

    children.fail(3).await;
    let wake = next_wake(&mut watcher, &mut woken).await;
    served.turn("wake-3", wake, vec![Act::Answer]).await;

    // The children behind delivered notices move on.
    let superseded = children.doc_id(0).await;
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
        &did,
        &children.doc_id(1).await,
        GoalStatus::Complete,
    )
    .await;
    let failed = load_request_row(&access, &children.doc_id(3).await).await;
    create_signed_child_retry(&access, &signer, &failed, "prefix-child-retry", 1).await;
    let third = user_turn("user-3").await;
    served.turn("user-3", third, vec![Act::Answer]).await;

    // A wake fails and its retry runs.
    children.settle(4).await;
    let wake = next_wake(&mut watcher, &mut woken).await;
    served.turn("failed-wake", wake, vec![Act::Fail]).await;
    // Recovery retries the session's newest request once its backoff has
    // passed. Timestamps hold whole seconds here, so age the rows the failed
    // wake shares one with: recaps nothing runs, and turns that ended first.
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
        access
            .write(
                mutation,
                &format!(
                    r#"mutation {{ update_AgentRequest(filter: {{session_id: {{_eq: "session-notice-prefix"}}, {filter}}}, input: {{{input}}}) {{ _docID }} }}"#,
                ),
            )
            .await
            .unwrap();
    }
    let identity: Arc<dyn NodeIdentity> = Arc::new(signer.clone());
    let redriven = RequestLifecycle::redrive_failed_background_wakeups_with_identities(
        &node,
        &did,
        std::slice::from_ref(&identity),
    )
    .await
    .unwrap();
    assert_eq!(redriven.redriven, 1, "{redriven:?}");
    let retry = next_wake(&mut watcher, &mut woken).await;
    served.turn("retried-wake", retry, vec![Act::Answer]).await;
    let fourth = user_turn("user-4").await;
    served
        .turn("user-4", fourth.clone(), vec![Act::Answer])
        .await;

    assert!(served.broken.is_empty(), "{}", served.broken.join("\n"));
    let last = serde_json::to_string(&served.previous.as_ref().unwrap().1).unwrap();
    for child in [0, 1, 2, 4, 5] {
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
    let load = |cursor| {
        gents_session::session::load_sequenced_history_for_request(
            &node,
            &fourth,
            None,
            cursor,
            gents_loop::provider_input::ProviderInputProfile::ClaudeMessages,
            false,
        )
    };
    let history = load(None).await.unwrap();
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
    let kept = load(Some(through_answer)).await.unwrap();
    assert_eq!(kept[0].document_id, history[notice].document_id);
    drop(watcher);
    drop(served);
    node.shutdown().await.unwrap();
    std::fs::remove_dir_all(&admission.path).unwrap();
}
