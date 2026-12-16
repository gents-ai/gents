//! Core questions a client reads and answers. Submit and the claim decide
//! whether a reply answers; preparing one only renders it.

use gents_protocol::document_query::Rendered;
use gents_protocol::mailbox_question::{MailboxQuestionAnswer, MailboxQuestionReply};
use gents_protocol::operations::question::{
    PreparedQuestionReply, QuestionListScope, QuestionOperationError,
};
use gents_protocol::question::{Question, QuestionResponse};
use gents_protocol::row::QuestionRow;
use gents_protocol::schemas::QUESTION_NAME;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::rows;

use crate::session::question::{question_hash, QuestionStatus};

type Result<T, E = QuestionOperationError> = std::result::Result<T, E>;

/// The questions the caller may read, newest first.
pub async fn list(access: &ConfigAccess, scope: QuestionListScope) -> Result<Vec<QuestionRow>> {
    use gents_protocol::document_query::{
        fields::question as fields, Direction, Filter, Query, Selection,
    };
    let mut query = Query::select(Selection::all().field(fields::DOC_ID))
        .order_by(fields::CREATED_AT, Direction::Desc);
    if scope == QuestionListScope::Open {
        query = query.filter(Filter::eq(fields::STATUS, QuestionStatus::Open.as_str()));
    }
    read(access, &query.render()).await
}

pub async fn get(access: &ConfigAccess, doc_id: &str) -> Result<QuestionRow> {
    use gents_protocol::document_query::{fields::question as fields, Filter, Query, Selection};
    let query = Query::select(Selection::all().field(fields::DOC_ID))
        .filter(Filter::eq(fields::DOC_ID, doc_id))
        .render();
    let mut found = read(access, &query).await?;
    if found.len() > 1 {
        return Err(QuestionOperationError::Ambiguous);
    }
    found.pop().ok_or(QuestionOperationError::Missing)
}

/// The reply that answers `question` with `response`, on the route it was
/// asked from.
pub fn prepare_reply(
    question: &QuestionRow,
    response: QuestionResponse,
) -> Result<PreparedQuestionReply> {
    let (Some(session_id), Some(agent_did)) = (
        question.session_id.clone(),
        question.reply_agent_did.clone(),
    ) else {
        return Err(QuestionOperationError::Unrouted);
    };
    let content =
        Question::from_payload(&question.question)?.reply_content(&question.title, &response)?;
    Ok(PreparedQuestionReply {
        question_doc_id: question.doc_id.clone(),
        node_did: question.node_did.clone(),
        agent_did,
        session_id,
        content,
        question_reply: MailboxQuestionReply {
            question_version: None,
            source_doc_id: question.doc_id.clone(),
            question_hash: question_hash(&question.question),
            answer: MailboxQuestionAnswer {
                option_ids: response.option_ids,
                free_text: response.free_text,
                skip: response.skip.then_some(true),
                question_hash: None,
            },
        },
    })
}

async fn read(access: &ConfigAccess, query: &Rendered) -> Result<Vec<QuestionRow>> {
    let response = access.read(query).await.map_err(passthrough)?;
    let response = query::QueryResponse::success(response.get("data").cloned().unwrap_or_default());
    rows(&response, QUESTION_NAME).map_err(passthrough)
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
