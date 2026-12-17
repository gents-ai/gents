use std::time::Duration;

use anyhow::Result;
use gents_protocol::graphql::escape_graphql_string;
use gents_protocol::operations::question::{
    PreparedQuestionReply, QuestionListInput, QuestionListScope, QuestionOperationError,
    QuestionView,
};
use gents_protocol::operations::request::{MessageSendInput, RequestReceipt, RequestRef};
use gents_protocol::question::QuestionResponse;
use gents_protocol::request_input::RequestInput;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_session::operations::question as operations;
use gents_store::config_client::{ConfigAccess, GraphqlSubscription};

use crate::cli::args::{QuestionAnswerArgs, QuestionCommand, QuestionItemArgs, QuestionListArgs};
use crate::cli::output_format::OutputFormat;
use crate::operation_failure::OperationFailure;
use crate::request_helpers::{client_signer, request_ref};
use crate::{print_json, resolve_config_access};

pub(crate) async fn dispatch(command: QuestionCommand) -> Result<()> {
    match command {
        QuestionCommand::List(args) => list(args).await,
        QuestionCommand::Show(args) => show(args).await,
        QuestionCommand::Answer(args) => answer(args).await,
    }
}

async fn list(args: QuestionListArgs) -> Result<()> {
    args.output
        .ensure_supported("automation question list", &[OutputFormat::Json])?;
    let (access, home_dir) =
        resolve_config_access(args.access.home.as_deref(), args.access.graphql.as_deref()).await?;
    let input = QuestionListInput {
        node_did: gents_service::home_state::resolve_node_did(
            Some(&home_dir),
            args.node_did.as_deref(),
        )?,
        scope: if args.all {
            QuestionListScope::All
        } else {
            QuestionListScope::Open
        },
        limit: args.limit,
    };
    let questions = operations::list(&access, &input).await.map_err(failure)?;
    print_json(&serde_json::to_value(questions)?)
}

async fn show(args: QuestionItemArgs) -> Result<()> {
    args.output
        .ensure_supported("automation question show", &[OutputFormat::Json])?;
    let (access, _) =
        resolve_config_access(args.access.home.as_deref(), args.access.graphql.as_deref()).await?;
    let question = operations::get(&access, &args.doc_id)
        .await
        .map_err(failure)?;
    print_json(&serde_json::to_value(question)?)
}

async fn answer(args: QuestionAnswerArgs) -> Result<()> {
    args.item
        .output
        .ensure_supported("automation question answer", &[OutputFormat::Json])?;
    let graphql = gents_service::home_state::resolve_graphql_endpoint(
        args.item.access.graphql.as_deref(),
        args.item.access.home.as_deref(),
    )
    .await?;
    let access = ConfigAccess::Graphql(graphql);
    let question = operations::get(&access, &args.item.doc_id)
        .await
        .map_err(|error| failure_on(error, &args.item.doc_id))?;
    let prepared = operations::prepare_reply(
        &question,
        QuestionResponse {
            option_ids: args.options,
            free_text: args.text,
            skip: args.skip,
        },
    )
    .map_err(|error| failure_on(error, &question.doc_id))?;
    let node_did = prepared.node_did.clone();
    let submitted = send_reply(&access, prepared).await?;
    let request = serde_json::json!({
        "request_id": submitted.request_id,
        "request_doc_id": submitted.request_doc_id,
        "session_id": submitted.session_id,
    });
    let sent = serde_json::json!({
        "outcome": "sent",
        "request": request,
        "question_doc_id": question.doc_id,
    });
    if args.no_wait {
        return print_json(&sent);
    }
    let decided = decided(
        &access,
        &question.doc_id,
        &request_ref(&node_did, &submitted.request_id),
        &submitted.request_doc_id,
        Duration::from_secs(args.timeout_secs),
        Duration::from_secs(args.poll_secs.max(1)),
    )
    .await?;
    let Some(question) = decided else {
        return print_json(&sent);
    };
    print_json(&serde_json::json!({
        "outcome": "answered",
        "request": request,
        "question": question,
    }))
}

/// The question once the claim has decided the reply: its answer names the reply's request, or
/// the request ended without that answer, which is the claim's refusal. None once neither the
/// question nor the request changed for `idle`: the reply was sent and is not decided yet. The
/// Agent's turn after the answer is not waited for.
async fn decided(
    access: &ConfigAccess,
    question_doc_id: &str,
    request: &RequestRef,
    request_doc_id: &str,
    idle: Duration,
    poll: Duration,
) -> Result<Option<QuestionView>> {
    let watched = |collection: &str, doc_id: &str| {
        format!(
            r#"subscription {{ {collection}(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            escape_graphql_string(doc_id)
        )
    };
    let mut question_changes = access
        .subscribe(&watched(
            gents_protocol::schemas::QUESTION_NAME,
            question_doc_id,
        ))
        .await
        .ok();
    let mut request_changes = access
        .subscribe(&watched("AgentRequest", request_doc_id))
        .await
        .ok();
    let mut seen = None;
    let mut deadline = nuclei::time::Instant::now() + idle;
    loop {
        let now = match look(
            async {
                let row = gents_session::operations::request::get(access, request)
                    .await
                    .map_err(OperationFailure::from)?;
                Ok((row.lifecycle_state, row.failure_reason))
            },
            async {
                operations::get(access, question_doc_id)
                    .await
                    .map_err(|error| failure_on(error, question_doc_id))
            },
            request_doc_id,
        )
        .await?
        {
            Look::Decided(question) => return Ok(Some(*question)),
            Look::Undecided(now) => now,
        };
        if seen.as_ref() != Some(&now) {
            seen = Some(now);
            deadline = nuclei::time::Instant::now() + idle;
        }
        let left = deadline.saturating_duration_since(nuclei::time::Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        let _ = nuclei::time::timeout(left.min(poll), async {
            nuclei::select! {
                () = changed(&mut question_changes) => {}
                () = changed(&mut request_changes) => {}
            }
        })
        .await;
    }
}

enum Look {
    Decided(Box<QuestionView>),
    Undecided((String, Option<RequestLifecycleState>)),
}

/// One look at a sent reply: its request, then the question. The claim writes the answer in the
/// transaction that admits the reply's request, so a request read as ended was decided before
/// the question is read, and that read shows what the claim decided. Read the other way round, a
/// reply whose claim and turn both land between the two reads shows an ended request beside a
/// question still without its answer, and reads as refused.
async fn look(
    request: impl std::future::Future<Output = Result<(Option<RequestLifecycleState>, Option<String>)>>,
    question: impl std::future::Future<Output = Result<QuestionView>>,
    request_doc_id: &str,
) -> Result<Look> {
    let (lifecycle_state, failure_reason) = request.await?;
    let question = question.await?;
    let answered = question
        .answer
        .as_ref()
        .is_some_and(|answer| answer.reply_request_doc_id.as_deref() == Some(request_doc_id));
    let ended = lifecycle_state.is_some_and(RequestLifecycleState::is_terminal);
    if answered || ended {
        operations::reply_outcome(&question, request_doc_id, failure_reason.as_deref())
            .map_err(|error| failure_on(error, &question.doc_id))?;
        return Ok(Look::Decided(Box::new(question)));
    }
    Ok(Look::Undecided((question.status, lifecycle_state)))
}

/// Resolves on the subscription's next event. An ended subscription never resolves again, and
/// leaves the wait to its poll.
async fn changed(changes: &mut Option<GraphqlSubscription>) {
    if let Some(subscription) = changes {
        if let Ok(Some(_)) = subscription.recv().await {
            return;
        }
        *changes = None;
    }
    std::future::pending().await
}

/// Sends the reply as a request the question caused, in the session that
/// asked it. Submit and the claim decide whether it answers.
pub(crate) async fn send_reply(
    access: &ConfigAccess,
    prepared: PreparedQuestionReply,
) -> Result<RequestReceipt> {
    let signer = client_signer(access)?;
    let receipt = gents::operations::request::send(
        access,
        &signer,
        MessageSendInput {
            node_did: prepared.node_did,
            session_id: Some(prepared.session_id),
            agent_did: Some(prepared.agent_did),
            content: prepared.content,
            input: RequestInput {
                question_reply: Some(prepared.question_reply),
                ..Default::default()
            },
            mailbox_item_id: Some(prepared.question_doc_id),
            ..Default::default()
        },
    )
    .await
    .map_err(OperationFailure::from)?;
    Ok(receipt)
}

/// A refused question operation, shown with the command that corrects it.
pub(crate) fn failure(error: QuestionOperationError) -> anyhow::Error {
    let next = error.recovery();
    crate::commands::refusal::Refusal::new(error, next).into()
}

/// A refused operation on the question `doc_id`, shown with the command that corrects it.
pub(crate) fn failure_on(error: QuestionOperationError, doc_id: &str) -> anyhow::Error {
    let next = error.recovery();
    crate::commands::refusal::Refusal::new(error, next)
        .on(doc_id)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(answered_by: Option<&str>) -> QuestionView {
        serde_json::from_value(serde_json::json!({
            "_docID": "q-1",
            "node_did": "did:key:node",
            "asker_did": "did:key:agent",
            "addressee_did": "did:key:person",
            "status": if answered_by.is_some() { "answered" } else { "open" },
            "title": "Size",
            "question": {
                "prompt": "Which size?",
                "options": [{"id": "small", "label": "Small"}, {"id": "large", "label": "Large"}]
            },
            "question_hash": "hash",
            "session_id": "session",
            "request_id": "asking",
            "reply_agent_did": "did:key:agent",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": null,
            "answer": answered_by.map(|reply| serde_json::json!({
                "_docID": "a-1",
                "answerer_did": "did:key:person",
                "response": {"option_ids": ["small"]},
                "question_hash": "hash",
                "reply_request_doc_id": reply,
                "created_at": "2026-01-01T00:00:01Z"
            })),
        }))
        .unwrap()
    }

    #[nuclei::test]
    async fn a_reply_claimed_and_finished_between_the_two_reads_is_reported_as_the_answer() {
        let landed = std::cell::Cell::new(false);
        let request = async {
            let state = if landed.replace(true) {
                RequestLifecycleState::Completed
            } else {
                RequestLifecycleState::Pending
            };
            Ok((Some(state), None))
        };
        let question = async { Ok(asked(landed.replace(true).then_some("reply-doc"))) };
        let Look::Decided(question) = look(request, question, "reply-doc").await.unwrap() else {
            panic!("the reply is decided once its answer is read");
        };
        assert_eq!(
            question.answer.unwrap().reply_request_doc_id.as_deref(),
            Some("reply-doc")
        );
    }

    #[test]
    fn a_refused_answer_names_the_question_to_show() {
        let refused = QuestionOperationError::Refused("the question is already answered".into());
        assert_eq!(
            failure_on(refused, "q-1").to_string(),
            "the reply did not answer: the question is already answered\nNext: gents automation question show q-1"
        );
    }
}
