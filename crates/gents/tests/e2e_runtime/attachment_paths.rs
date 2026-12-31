//! What a person's file becomes on each path it takes: the block the provider
//! receives, the turn that follows, and the saved trace.

use std::collections::{BTreeMap, BTreeSet};

use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime, ProviderWire};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse, StreamScript,
};
use gents_protocol::operations::request::{ReissueKind, RequestRef, RequestReissueInput};
use gents_protocol::request_admission::AgentRequestAdmissionRecord;
use gents_protocol::request_input::{
    AuthoredRequestInput, QueueDelivery, QueuePolicy, QueueSource, RequestAttachment, RequestInput,
    RequestQueue,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::schemas::{ATTACHMENT, ATTACHMENT_NAME};
use gents_session::request::lifecycle::{
    pending_steer_edit, pending_user_queue, submit_pending_user_edit, submit_pending_user_steer,
    PendingMessageEdit, PendingQueueEdit, SteeredMessage,
};
use gents_session::session::{fork_on, ForkBoundary, ForkParams};
use gents_store::identity::NodeIdentity;
use serde_json::{json, Value};

use super::rendered_request_capture::rendered_requests_as;
use crate::support::interrupt::wait_for_request_terminal_state;

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aWQAAAABJRU5ErkJggg==";
const PDF: &str = "JVBERi0xLjQ=";
const SESSION: &str = "files";
const CHECKPOINT_PROMPT: &str = "Produce the required structured continuation checkpoint now.";

fn image() -> RequestAttachment {
    file("pixel.png", "image/png", PNG)
}

fn pdf() -> RequestAttachment {
    file("note.pdf", "application/pdf", PDF)
}

fn file(name: &str, media_type: &str, data: &str) -> RequestAttachment {
    RequestAttachment {
        name: name.into(),
        media_type: media_type.into(),
        data: data.into(),
    }
}

fn image_block(wire: ProviderWire) -> Value {
    let url = format!("data:image/png;base64,{PNG}");
    match wire {
        ProviderWire::Chat => {
            json!({"type": "image_url", "image_url": {"url": url, "detail": "auto"}})
        }
        ProviderWire::Responses => {
            json!({"type": "input_image", "image_url": url, "detail": "auto"})
        }
        ProviderWire::Claude => {
            json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG}})
        }
    }
}

fn pdf_block(wire: ProviderWire) -> Value {
    match wire {
        ProviderWire::Chat => unreachable!("Chat Completions takes no PDF"),
        ProviderWire::Responses => {
            json!({"type": "input_file", "filename": "document.pdf", "file_data": format!("data:application/pdf;base64,{PDF}")})
        }
        ProviderWire::Claude => {
            json!({"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": PDF}})
        }
    }
}

/// The conversation a body carries, whatever its wire calls it.
fn conversation(body: &Value) -> &Value {
    body.get("messages").unwrap_or(&body["input"])
}

fn is_file_block(value: &Value) -> bool {
    matches!(
        value["type"].as_str(),
        Some("image" | "document" | "image_url" | "input_image" | "input_file" | "file")
    )
}

/// Every image and PDF block of the conversation, in order. Claude's cache
/// marker sits on whichever block ends the conversation, file or not.
fn files(value: &Value) -> Vec<Value> {
    match value {
        block if is_file_block(block) => {
            let mut block = block.clone();
            block.as_object_mut().unwrap().remove("cache_control");
            vec![block]
        }
        Value::Array(items) => items.iter().flat_map(files).collect(),
        Value::Object(fields) => fields.values().flat_map(files).collect(),
        _ => Vec::new(),
    }
}

/// `value` with the content of its image and PDF blocks left out.
fn without_file_content(value: &Value) -> Value {
    match value {
        block if is_file_block(block) => json!({"type": block["type"]}),
        Value::Array(items) => items.iter().map(without_file_content).collect(),
        Value::Object(fields) => fields
            .iter()
            .map(|(name, value)| (name.clone(), without_file_content(value)))
            .collect(),
        other => other.clone(),
    }
}

struct Chat {
    backend: ScriptedBackend,
    home: AgentRuntimeHome,
    runtime: BootedRuntime,
}

impl Chat {
    /// A running Agent whose provider answers in the order of `responses`,
    /// then repeats the last.
    async fn start(name: &str, wire: ProviderWire, responses: Vec<StreamResponse>) -> Self {
        Self::start_with_plans(name, wire, vec![StreamPlan::new("", responses)]).await
    }

    async fn start_with_plans(name: &str, wire: ProviderWire, plans: Vec<StreamPlan>) -> Self {
        let backend = ScriptedBackend::start_with_plans("default", plans).unwrap();
        let home = AgentRuntimeHome::start_on(name, backend.endpoint(), wire).await;
        let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;
        Self {
            backend,
            home,
            runtime,
        }
    }

    async fn submit(
        &self,
        session: &str,
        request: &str,
        text: &str,
        input: RequestInput<RequestAttachment>,
    ) -> String {
        self.home
            .submit_request_with_input(&self.home.binding.agent_did, request, session, text, input)
            .await
    }

    async fn send(&self, request: &str, text: &str, files: Vec<RequestAttachment>) -> String {
        let input = RequestInput {
            attachments: files,
            ..Default::default()
        };
        self.submit(SESSION, request, text, input).await
    }

    /// A message that waits for `running` to end.
    async fn queue(
        &self,
        running: &str,
        request: &str,
        text: &str,
        files: Vec<RequestAttachment>,
    ) -> String {
        let input = RequestInput {
            attachments: files,
            queue: Some(RequestQueue {
                source: QueueSource::User,
                policy: QueuePolicy::Append,
                delivery: QueueDelivery::Queue,
                position: None,
                key: None,
                queued_after_request_id: Some(running.into()),
                interrupted_request_id: None,
                background_completion_wake_version: None,
            }),
            ..Default::default()
        };
        self.submit(SESSION, request, text, input).await
    }

    async fn end_of(&self, request_doc: &str) -> RequestLifecycleState {
        wait_for_request_terminal_state(&self.home.agent_access(), request_doc).await
    }

    async fn completes(&self, request_doc: &str) {
        assert_eq!(
            self.end_of(request_doc).await,
            RequestLifecycleState::Completed
        );
    }

    /// Sends a message and returns the body its answer came from.
    async fn ask(&self, request: &str, text: &str, files: Vec<RequestAttachment>) -> Value {
        let sent = self.send(request, text, files).await;
        self.completes(&sent).await;
        self.bodies().pop().unwrap()
    }

    fn bodies(&self) -> Vec<Value> {
        self.backend.observed_turn_completion_bodies()
    }

    /// The saved trace of `request` is the body sent, up to how a file's
    /// content is written.
    async fn assert_traced(&self, request: &str, body: &Value) {
        let rows = rendered_requests_as(&self.home.home.user_access, request).await;
        assert_eq!(rows.len(), 1, "one model call for {request}");
        let trace: Value = serde_json::from_str(rows[0]["request_json"].as_str().unwrap()).unwrap();
        assert_eq!(without_file_content(&trace), without_file_content(body));
        assert_eq!(
            files(conversation(&trace)).len(),
            files(conversation(body)).len()
        );
    }

    async fn stop(self) {
        self.runtime.shutdown().await.unwrap();
    }
}

fn reply(text: &str) -> StreamResponse {
    StreamResponse::text(text)
}

#[nuclei::test(threads = 2)]
async fn chat_completions_refuses_a_pdf() {
    let chat = Chat::start("chat-pdf", ProviderWire::Chat, vec![reply("here")]).await;
    let sent = chat.send("pdf", "Read this", vec![pdf()]).await;
    assert_eq!(chat.end_of(&sent).await, RequestLifecycleState::Failed);
    assert!(chat.bodies().is_empty(), "nothing reaches the provider");
    let next = chat.ask("next", "Are you there?", Vec::new()).await;
    assert!(files(conversation(&next)).is_empty());
    assert!(
        !next.to_string().contains("Read this"),
        "the refused message is not in the history of the next one"
    );
    chat.stop().await;
}

async fn the_provider_receives_an_image_and_a_pdf(name: &str, wire: ProviderWire) {
    let chat = Chat::start(name, wire, vec![reply("seen")]).await;
    let first = chat.ask("first", "Read both", vec![image(), pdf()]).await;
    let expected = vec![image_block(wire), pdf_block(wire)];
    assert_eq!(files(conversation(&first)), expected);
    chat.assert_traced("first", &first).await;
    let second = chat.ask("second", "What did they say?", Vec::new()).await;
    assert_eq!(files(conversation(&second)), expected);
    chat.assert_traced("second", &second).await;
    assert!(
        !first.to_string().contains("gents_attachment")
            && !second.to_string().contains("gents_attachment"),
        "storage metadata stays native"
    );
    chat.stop().await;
}

#[nuclei::test(threads = 2)]
async fn responses_receives_an_image_and_a_pdf() {
    the_provider_receives_an_image_and_a_pdf("responses-files", ProviderWire::Responses).await;
}

#[nuclei::test(threads = 2)]
async fn claude_receives_an_image_and_a_pdf() {
    the_provider_receives_an_image_and_a_pdf("claude-files", ProviderWire::Claude).await;
}

#[nuclei::test(threads = 2)]
async fn a_repeated_file_reaches_the_provider_each_time() {
    let wire = ProviderWire::Responses;
    let chat = Chat::start("repeated-file", wire, vec![reply("seen")]).await;
    let first = chat.ask("first", "Compare", vec![image(), image()]).await;
    assert_eq!(files(conversation(&first)), vec![image_block(wire); 2]);
    let second = chat.ask("second", "And this one", vec![image()]).await;
    assert_eq!(files(conversation(&second)), vec![image_block(wire); 3]);
    chat.stop().await;
}

#[nuclei::test(threads = 2)]
async fn a_queued_file_runs_with_its_message() {
    let wire = ProviderWire::Responses;
    let chat = Chat::start("queued-file", wire, vec![reply("done")]).await;
    let held = chat.backend.hold("running-message");
    let running = chat.send("running", "running-message", Vec::new()).await;
    held.entered().await;
    let queued = chat
        .queue("running", "queued", "Then read this", vec![pdf()])
        .await;
    held.release();
    chat.completes(&running).await;
    chat.completes(&queued).await;
    let bodies = chat.bodies();
    assert_eq!(bodies.len(), 2);
    assert!(files(conversation(&bodies[0])).is_empty());
    assert_eq!(files(conversation(&bodies[1])), vec![pdf_block(wire)]);
    chat.stop().await;
}

#[nuclei::test(threads = 2)]
async fn an_edited_queue_message_runs_with_its_files() {
    let wire = ProviderWire::Responses;
    let chat = Chat::start("edited-queue-file", wire, vec![reply("done")]).await;
    let held = chat.backend.hold("running-message");
    let running = chat.send("running", "running-message", Vec::new()).await;
    held.entered().await;
    let grows = chat
        .queue("running", "grows", "Read one", vec![image()])
        .await;
    let shrinks = chat
        .queue("running", "shrinks", "Read none", vec![pdf()])
        .await;
    let home = &chat.home.home;
    let edited = |doc: &str, text: &str, files| PendingMessageEdit {
        request_doc_id: doc.into(),
        content: text.into(),
        authored_input: Some(AuthoredRequestInput {
            attachments: files,
            ..Default::default()
        }),
    };
    let receipt = submit_pending_user_edit(
        &home.user_access,
        &home.user,
        AgentRequestAdmissionRecord::client(home.user.did()),
        home.node_did(),
        SESSION,
        PendingQueueEdit {
            expected_request_doc_ids: vec![grows.clone(), shrinks.clone()],
            selected_request_doc_ids: vec![grows.clone(), shrinks.clone()],
            messages: vec![
                edited(&grows, "Read two", vec![image(), pdf()]),
                edited(&shrinks, "Read nothing", Vec::new()),
            ],
        },
    )
    .await
    .unwrap();
    held.release();
    chat.completes(&running).await;
    for replacement in &receipt.request_doc_ids {
        chat.completes(replacement).await;
    }
    let bodies = chat.bodies();
    assert_eq!(bodies.len(), 3);
    let expected = vec![image_block(wire), pdf_block(wire)];
    assert_eq!(files(conversation(&bodies[1])), expected);
    assert!(bodies[1].to_string().contains("Read two"));
    assert_eq!(
        files(conversation(&bodies[2])),
        expected,
        "the second message lost its file, the first keeps both in history"
    );
    assert!(bodies[2].to_string().contains("Read nothing"));
    chat.stop().await;
}

#[nuclei::test(threads = 2)]
async fn a_steered_message_keeps_its_file() {
    let wire = ProviderWire::Responses;
    let chat = Chat::start(
        "steered-file",
        wire,
        vec![
            StreamResponse::Stream(StreamScript::paused("running-message", ["half an answer"])),
            reply("the whole answer"),
        ],
    )
    .await;
    let running = chat.send("running", "running-message", Vec::new()).await;
    chat.backend.wait_for_chunks("running-message", 1).await;
    let queued = chat
        .queue("running", "queued", "Look at this first", vec![image()])
        .await;
    let home = &chat.home.home;
    let snapshot = pending_user_queue(&home.user_access, home.node_did(), SESSION, home.user.did())
        .await
        .unwrap();
    let steer = pending_steer_edit(&snapshot, vec![queued.clone()], &queued).unwrap();
    submit_pending_user_steer(
        &home.user_access,
        &home.user,
        AgentRequestAdmissionRecord::client(home.user.did()),
        home.node_did(),
        SESSION,
        steer,
        SteeredMessage {
            expected_turn_doc_id: None,
            request_doc_id: &queued,
            request_id: None,
        },
    )
    .await
    .unwrap();
    chat.backend.release("running-message");
    chat.completes(&running).await;
    let bodies = chat.bodies();
    assert_eq!(
        bodies.len(),
        2,
        "the running turn reads the steered message"
    );
    assert_eq!(files(conversation(&bodies[1])), vec![image_block(wire)]);
    assert!(bodies[1].to_string().contains("Look at this first"));
    chat.stop().await;
}

/// Sends the failed or stale `parent` again as `kind`.
async fn reissue(chat: &Chat, kind: ReissueKind, parent: &str) -> (String, String) {
    let home = &chat.home.home;
    let receipt = gents_session::operations::request::reissue(
        &home.user_access,
        &home.user,
        RequestReissueInput {
            kind,
            parent: RequestRef {
                node_did: home.node_did().into(),
                requester_did: Some(home.user.did().into()),
                request_id: parent.into(),
            },
            request_id: None,
        },
    )
    .await
    .unwrap();
    let doc = chat.home.request_doc(&receipt.request_id).await;
    (doc, receipt.session_id)
}

#[nuclei::test(threads = 2)]
async fn a_retry_keeps_its_file() {
    let wire = ProviderWire::Responses;
    let chat = Chat::start(
        "retried-file",
        wire,
        vec![StreamResponse::bad_request("refused once"), reply("seen")],
    )
    .await;
    let sent = chat.send("first", "Read this", vec![pdf()]).await;
    assert_eq!(chat.end_of(&sent).await, RequestLifecycleState::Failed);
    let (retried, session) = reissue(&chat, ReissueKind::Retry, "first").await;
    assert_eq!(session, SESSION);
    chat.completes(&retried).await;
    let body = chat.bodies().pop().unwrap();
    assert_eq!(files(conversation(&body)).last(), Some(&pdf_block(wire)));
    chat.stop().await;
}

#[nuclei::test(threads = 2)]
async fn a_resend_into_a_new_session_keeps_its_file() {
    let wire = ProviderWire::Responses;
    let chat = Chat::start("resent-file", wire, vec![reply("seen")]).await;
    let input = RequestInput {
        attachments: vec![image(), pdf()],
        ..Default::default()
    };
    let expired = "2026-01-01T00:00:00Z".to_owned();
    let stale = chat
        .home
        .submit_request_until(
            &chat.home.binding.agent_did,
            "stale",
            SESSION,
            "Read both",
            input,
            Some(expired),
        )
        .await;
    assert_eq!(chat.end_of(&stale).await, RequestLifecycleState::Dead);
    assert!(chat.bodies().is_empty());
    let (resent, session) = reissue(&chat, ReissueKind::Resend, "stale").await;
    assert_ne!(session, SESSION);
    chat.completes(&resent).await;
    let body = chat.bodies().pop().unwrap();
    assert_eq!(
        files(conversation(&body)),
        vec![image_block(wire), pdf_block(wire)]
    );
    chat.stop().await;
}

#[nuclei::test(threads = 2)]
async fn a_fork_answers_with_its_files() {
    let wire = ProviderWire::Responses;
    let chat = Chat::start("forked-file", wire, vec![reply("seen")]).await;
    chat.ask("first", "Read this", vec![image()]).await;
    chat.ask("second", "And this", vec![pdf()]).await;
    let home = &chat.home.home;
    let fork = fork_on(
        &home.user_access,
        ForkParams {
            source_session_id: SESSION,
            boundary: ForkBoundary::UserTurn(1),
            caller_node_did: home.node_did(),
            caller_requester_did: Some(home.user.did()),
            target_agent_did: None,
        },
    )
    .await
    .unwrap();
    let sent = chat
        .submit(
            &fork.session_id,
            "in-fork",
            "What was it?",
            RequestInput::default(),
        )
        .await;
    chat.completes(&sent).await;
    let body = chat.bodies().pop().unwrap();
    assert_eq!(
        files(conversation(&body)),
        vec![image_block(wire)],
        "the fork holds the file before its cut and not the one after"
    );
    chat.stop().await;
}

#[nuclei::test(threads = 2)]
async fn compaction_reads_the_file_and_the_next_turn_continues() {
    let wire = ProviderWire::Responses;
    let checkpoint = json!({
        "goal": "continue the conversation",
        "constraints_and_preferences": [],
        "completed_work": ["read the picture"],
        "in_progress": [],
        "blockers": [],
        "current_work": ["answering"],
        "key_decisions": [],
        "errors_and_fixes": [],
        "verification": [],
        "uncertainties": [],
        "next_actions": ["answer"],
        "critical_context": ["the picture is one pixel"],
    })
    .to_string();
    let long_answer = "x".repeat(120_000);
    let chat = Chat::start_with_plans(
        "compacted-file",
        wire,
        vec![
            StreamPlan::new(CHECKPOINT_PROMPT, vec![reply(&checkpoint)]),
            StreamPlan::new("", vec![reply(&long_answer)]),
        ],
    )
    .await;
    chat.ask("first", "Describe this", vec![image()]).await;
    for turn in 2..=5 {
        chat.ask(&format!("turn-{turn}"), "Go on", Vec::new()).await;
    }
    let bodies = chat.bodies();
    let summaries = bodies
        .iter()
        .filter(|body| body.to_string().contains(CHECKPOINT_PROMPT))
        .collect::<Vec<_>>();
    assert!(!summaries.is_empty(), "the long answers are compacted");
    assert_eq!(
        files(conversation(summaries[0])),
        vec![image_block(wire)],
        "the summary is written from the file itself"
    );
    let last = bodies.last().unwrap();
    assert!(last.to_string().contains("the picture is one pixel"));
    assert!(files(conversation(last)).is_empty());
    let mut recorded_summaries = 0;
    for request in ["first", "turn-2", "turn-3", "turn-4", "turn-5"] {
        for row in rendered_requests_as(&chat.home.home.user_access, request).await {
            let record = row["request_json"].as_str().unwrap();
            assert!(!record.contains(PNG), "{request} records the file's bytes");
            recorded_summaries += usize::from(record.contains(CHECKPOINT_PROMPT));
        }
    }
    assert_eq!(recorded_summaries, summaries.len());
    chat.stop().await;
}

#[nuclei::test(threads = 2)]
async fn a_lost_file_is_named_and_a_new_session_takes_it() {
    let wire = ProviderWire::Responses;
    let chat = Chat::start("lost-file", wire, vec![reply("seen")]).await;
    let held = || file("plan.pdf", "application/pdf", PDF);
    chat.ask("first", "Read both", vec![image(), held()]).await;
    let user = &chat.home.home.user_access;
    let stored = user
        .execute("{ Attachment { _docID data } }")
        .await
        .unwrap();
    let lost = stored["data"]["Attachment"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["data"] == PDF)
        .unwrap()["_docID"]
        .as_str()
        .unwrap();
    user.transact_write("test.attachment_paths.lose", |txn| {
        Box::pin(txn.delete_document_with_schema(ATTACHMENT_NAME, lost, ATTACHMENT))
    })
    .await
    .unwrap();

    let refused = chat.send("second", "And now?", Vec::new()).await;
    assert_eq!(chat.end_of(&refused).await, RequestLifecycleState::Failed);
    let row = user
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{refused}" }} }}) {{ failure_reason }} }}"#
        ))
        .await
        .unwrap();
    let reason = row["data"]["AgentRequest"][0]["failure_reason"]
        .as_str()
        .unwrap();
    assert!(
        reason.ends_with(
            "This session no longer holds the file plan.pdf. \
             Start a new session and attach the file there."
        ),
        "{reason}"
    );

    let input = RequestInput {
        attachments: vec![held()],
        ..Default::default()
    };
    let moved = chat.submit("elsewhere", "third", "Here it is", input).await;
    chat.completes(&moved).await;
    let body = chat.bodies().pop().unwrap();
    assert_eq!(files(conversation(&body)), vec![pdf_block(wire)]);
    chat.stop().await;
}

#[nuclei::test(threads = 2)]
async fn claude_replays_reasoning_after_a_file() {
    let thinks = |thought: &str, answer: &str| {
        StreamResponse::streams(
            "",
            vec![StreamChunk::reasoning(thought), StreamChunk::text(answer)],
        )
    };
    let chat = Chat::start(
        "claude-reasoning",
        ProviderWire::Claude,
        vec![
            thinks("a single pixel", "one pixel"),
            thinks("more", "more"),
        ],
    )
    .await;
    chat.ask("first", "Describe both", vec![image(), pdf()])
        .await;
    let second = chat.ask("second", "Are you sure?", Vec::new()).await;
    let thought =
        json!({"type": "thinking", "thinking": "a single pixel", "signature": "scripted"});
    let assistant = conversation(&second)
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["content"][0], thought);
    chat.stop().await;
}

/// The context breakdown of a call is offered only while the saved trace and
/// the recorded estimate agree.
#[nuclei::test(threads = 2)]
async fn context_details_match_a_call_with_an_image() {
    let chat = Chat::start("context-details", ProviderWire::Chat, vec![reply("seen")]).await;
    let body = chat.ask("first", "Describe this", vec![image()]).await;
    assert_eq!(
        files(conversation(&body)),
        vec![image_block(ProviderWire::Chat)]
    );
    let home = &chat.home.home;
    let context = gents_tools::native::load_session_investigation(
        &home.user_access,
        home.node_did(),
        SESSION,
    )
    .await
    .unwrap()
    .latest_context
    .unwrap();
    let details = gents_session::usage::context_details::load_session_context_details(
        &home.user_access,
        home.node_did(),
        Some(home.user.did()),
        SESSION,
        &context,
    )
    .await
    .unwrap()
    .expect("the trace matches the recorded estimate");
    assert!(details.user_input_tokens > 0);
    chat.stop().await;
}

/// How many documents each runtime collection holds for its User, its Agent
/// and its node together. The search index and the session recap follow the
/// transcript on their own time, so neither the index, the recap's request and
/// the rows naming it, nor the shared capture blocks are counted.
async fn document_counts(chat: &Chat) -> BTreeMap<&'static str, usize> {
    let readers = [
        chat.home.home.user_access.clone(),
        chat.home.agent_access(),
        chat.home.home.node_access(),
    ];
    let mut documents = BTreeMap::new();
    for collection in gents_store::schema::catalog::runtime_collection_names()
        .filter(|name| !["SessionSearchChunk", "RenderedRequestBlock"].contains(name))
    {
        let owner = match collection {
            "AgentOutputSegment"
            | "AgentRequestRetryBudget"
            | "InferenceCall"
            | "RenderedRequest" => "request_doc_id",
            _ => "_docID",
        };
        let mut rows = BTreeMap::new();
        for reader in &readers {
            let response = reader
                .execute(&format!("{{ {collection} {{ _docID {owner} }} }}"))
                .await
                .unwrap();
            let found = response["data"][collection].as_array().unwrap();
            rows.extend(
                found
                    .iter()
                    .map(|row| (row["_docID"].to_string(), row[owner].to_string())),
            );
        }
        documents.insert(collection, rows);
    }
    let mut recaps = BTreeSet::new();
    for reader in &readers {
        let response = reader
            .execute(r#"{ AgentRequest(filter: { purpose: { _eq: "recap" } }) { _docID } }"#)
            .await
            .unwrap();
        let found = response["data"]["AgentRequest"].as_array().unwrap();
        recaps.extend(found.iter().map(|row| row["_docID"].to_string()));
    }
    documents
        .into_iter()
        .map(|(collection, rows)| {
            let counted = rows
                .values()
                .filter(|owner| !recaps.contains(*owner))
                .count();
            (collection, counted)
        })
        .collect()
}

#[nuclei::test(threads = 2)]
async fn a_plain_conversation_is_unchanged() {
    let chat = Chat::start("plain", ProviderWire::Responses, vec![reply("hello")]).await;
    let before = document_counts(&chat).await;
    let first = chat.ask("first", "Hi", Vec::new()).await;
    chat.ask("second", "Hi again", Vec::new()).await;
    let after = document_counts(&chat).await;
    assert!(files(conversation(&first)).is_empty());
    let added = after
        .iter()
        .filter(|(name, count)| **count != before[*name])
        .map(|(name, count)| (*name, count - before[name]))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        added,
        BTreeMap::from([
            ("AgentMessage", 6),
            ("AgentOutputSegment", 8),
            ("AgentRequest", 2),
            ("AgentRequestRetryBudget", 2),
            ("AgentSession", 1),
            ("AgentSessionInterrupt", 1),
            ("GoalObservation", 1),
            ("InferenceCall", 2),
            ("RenderedRequest", 2),
        ])
    );
    chat.stop().await;
}
