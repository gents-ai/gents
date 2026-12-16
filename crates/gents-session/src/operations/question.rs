//! Core questions a client reads and answers. Submit and the claim decide
//! whether a reply answers; preparing one only renders it.

use gents_documents::views::automation::{QuestionAnswerRows, QuestionRows};
use gents_protocol::mailbox_question::{MailboxQuestionAnswer, MailboxQuestionReply};
use gents_protocol::operations::question::{
    PreparedQuestionReply, QuestionAnswerView, QuestionListInput, QuestionListScope,
    QuestionOperationError, QuestionView,
};
use gents_protocol::question::{Question, QuestionResponse};
use gents_protocol::row::{QuestionAnswerRow, QuestionRow};
use gents_store::config_client::ConfigAccess;

use crate::session::question::question_hash;

type Result<T, E = QuestionOperationError> = std::result::Result<T, E>;

/// The questions put to the caller, newest first. Narrowed to the caller as
/// addressee: a reader that bypasses document access reads every question.
pub async fn list(access: &ConfigAccess, input: &QuestionListInput) -> Result<Vec<QuestionView>> {
    let mut view = QuestionRows::new(&input.node_did)
        .for_reader()
        .limit(input.limit);
    if input.scope == QuestionListScope::Open {
        view = view.open();
    }
    let rows = access.read_view(&view).await.map_err(passthrough)?;
    views(access, rows).await
}

pub async fn get(access: &ConfigAccess, doc_id: &str) -> Result<QuestionView> {
    use gents_protocol::document_query::{fields::question as fields, Filter, Query, Selection};
    let query = Query::select(Selection::all().field(fields::DOC_ID))
        .filter(Filter::eq(fields::DOC_ID, doc_id))
        .render();
    let response = access.read(&query).await.map_err(passthrough)?;
    let response = query::QueryResponse::success(response.get("data").cloned().unwrap_or_default());
    let mut found: Vec<QuestionRow> =
        gents_store::graphql::rows(&response, gents_protocol::schemas::QUESTION_NAME)
            .map_err(passthrough)?;
    if found.len() > 1 {
        return Err(QuestionOperationError::Ambiguous);
    }
    let row = found.pop().ok_or(QuestionOperationError::Missing)?;
    views(access, vec![row])
        .await?
        .pop()
        .ok_or(QuestionOperationError::Missing)
}

async fn views(access: &ConfigAccess, rows: Vec<QuestionRow>) -> Result<Vec<QuestionView>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let answers = access
        .read_view(&QuestionAnswerRows::for_questions(
            rows.iter().map(|row| row.doc_id.clone()).collect(),
        ))
        .await
        .map_err(passthrough)?;
    rows.into_iter()
        .map(|row| {
            let answer = answers
                .iter()
                .find(|answer| answer.question_doc_id == row.doc_id)
                .map(answer_view)
                .transpose()?;
            question_view(row, answer)
        })
        .collect()
}

fn question_view(row: QuestionRow, answer: Option<QuestionAnswerView>) -> Result<QuestionView> {
    Ok(QuestionView {
        question: Question::from_payload(&row.question).map_err(passthrough)?,
        question_hash: question_hash(&row.question),
        doc_id: row.doc_id,
        node_did: row.node_did,
        asker_did: row.asker_did,
        addressee_did: row.addressee_did,
        status: row.status,
        title: row.title,
        session_id: row.session_id,
        request_id: row.request_id,
        reply_agent_did: row.reply_agent_did,
        created_at: row.created_at,
        updated_at: row.updated_at,
        answer,
    })
}

fn answer_view(row: &QuestionAnswerRow) -> Result<QuestionAnswerView> {
    Ok(QuestionAnswerView {
        doc_id: row.doc_id.clone(),
        answerer_did: row.answerer_did.clone(),
        response: serde_json::from_str(&row.answer).map_err(passthrough)?,
        question_hash: row.question_hash.clone(),
        reply_request_doc_id: row.reply_request_doc_id.clone(),
        created_at: row.created_at.clone(),
    })
}

/// The reply that answers `question` with `response`, on the route it was
/// asked from.
pub fn prepare_reply(
    question: &QuestionView,
    response: QuestionResponse,
) -> Result<PreparedQuestionReply> {
    let (Some(session_id), Some(agent_did)) = (
        question.session_id.clone(),
        question.reply_agent_did.clone(),
    ) else {
        return Err(QuestionOperationError::Unrouted);
    };
    let content = question
        .question
        .reply_content(&question.title, &response)?;
    Ok(PreparedQuestionReply {
        question_doc_id: question.doc_id.clone(),
        node_did: question.node_did.clone(),
        agent_did,
        session_id,
        content,
        question_reply: MailboxQuestionReply {
            question_version: None,
            source_doc_id: question.doc_id.clone(),
            question_hash: question.question_hash.clone(),
            answer: MailboxQuestionAnswer {
                option_ids: response.option_ids,
                free_text: response.free_text,
                skip: response.skip.then_some(true),
                question_hash: None,
            },
        },
    })
}

/// How a sent reply ended, read once its request is terminal: it answered
/// when the question's answer names it. The claim writes that answer in the
/// transaction that admits the reply.
pub fn reply_outcome(
    question: &QuestionView,
    reply_request_doc_id: &str,
    failure_reason: Option<&str>,
) -> Result<QuestionAnswerView> {
    let refused = |reason: &str| Err(QuestionOperationError::Refused(reason.to_owned()));
    match (&question.answer, failure_reason) {
        (Some(answer), _)
            if answer.reply_request_doc_id.as_deref() == Some(reply_request_doc_id) =>
        {
            Ok(answer.clone())
        }
        (_, Some(reason)) => refused(reason),
        (Some(_), None) => refused("another reply answered the question first"),
        (None, None) => refused("the reply did not answer the question"),
    }
}

fn passthrough<E>(error: E) -> QuestionOperationError
where
    E: Into<anyhow::Error>,
{
    QuestionOperationError::Passthrough(gents_protocol::error_chain::PassedThrough::new(Into::<
        anyhow::Error,
    >::into(
        error
    )))
}
