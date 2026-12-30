//! Core questions a client reads and answers. Submit and the claim decide
//! whether a reply answers; preparing one only renders it.

use gents_documents::views::automation::{QuestionAnswerRows, QuestionRows};
use gents_protocol::operations::question::{
    PreparedQuestionReply, QuestionAnswerView, QuestionListInput, QuestionListScope,
    QuestionOperationError, QuestionView,
};
use gents_protocol::question::{Question, QuestionReply, QuestionResponse};
use gents_protocol::row::{QuestionAnswerRow, QuestionRow};
use gents_store::config_client::ConfigAccess;

use crate::session::question::{authentic_question_doc_ids, question_hash};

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
    if let Some(session_id) = input.session_id.as_deref() {
        view = view.sessions(vec![session_id.to_owned()]);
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
    let authentic = authentic_question_doc_ids(access, &rows)
        .await
        .map_err(passthrough)?;
    let mut verified = Vec::with_capacity(rows.len());
    for row in rows {
        if authentic.contains(&row.doc_id) {
            verified.push(row);
        } else {
            tracing::warn!(
                doc_id = %row.doc_id,
                asker_did = %row.asker_did,
                "skipping Question row with unverified provenance"
            );
        }
    }
    if verified.is_empty() {
        return Ok(Vec::new());
    }
    let answers = access
        .read_view(&QuestionAnswerRows::for_questions(
            verified.iter().map(|row| row.doc_id.clone()).collect(),
        ))
        .await
        .map_err(passthrough)?;
    let mut out = Vec::with_capacity(verified.len());
    for row in verified {
        let question = match Question::from_payload(&row.question) {
            Ok(question) => question,
            Err(error) => {
                tracing::warn!(
                    doc_id = %row.doc_id,
                    %error,
                    "skipping malformed Question row"
                );
                continue;
            }
        };
        let answer = answers
            .iter()
            .find(|answer| {
                answer.question_id.as_deref() == Some(row.doc_id.as_str())
                    && answer.question_doc_id == row.doc_id
            })
            .and_then(|answer| match answer_view(answer) {
                Ok(view) => Some(view),
                Err(error) => {
                    tracing::warn!(
                        doc_id = %answer.doc_id,
                        question_doc_id = %row.doc_id,
                        %error,
                        "skipping malformed QuestionAnswer row"
                    );
                    None
                }
            });
        out.push(question_view(row, question, answer));
    }
    Ok(out)
}

fn question_view(
    row: QuestionRow,
    question: Question,
    answer: Option<QuestionAnswerView>,
) -> QuestionView {
    QuestionView {
        question,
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
    }
}

fn answer_view(
    row: &QuestionAnswerRow,
) -> std::result::Result<QuestionAnswerView, serde_json::Error> {
    Ok(QuestionAnswerView {
        doc_id: row.doc_id.clone(),
        answerer_did: row.answerer_did.clone(),
        response: serde_json::from_str(&row.answer)?,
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
        question_reply: QuestionReply {
            source_doc_id: question.doc_id.clone(),
            question_hash: question.question_hash.clone(),
            answer: response,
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
