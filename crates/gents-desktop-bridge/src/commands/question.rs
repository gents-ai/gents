use crate::client_runtime::ClientRuntime;
use anyhow::Result;
use gents_protocol::operations::question::{PreparedQuestionReply, QuestionOperationError};
use gents_protocol::question::{Question, QuestionResponse};
use gents_protocol::row::QuestionRow;

use super::super::types::{QuestionObservation, QuestionObservationRequest, QuestionView};

fn question_read_access(
    core: &ClientRuntime,
    node_did: &str,
) -> Result<gents_store::config_client::ConfigAccess> {
    core.operator_graphql(node_did)
        .map(gents_store::config_client::ConfigAccess::Graphql)
        .ok_or_else(|| {
            anyhow::anyhow!("Connect this runtime before reading or answering questions.")
        })
}

/// The question `question_id` read at its node, and whether it is settled
/// there (Lean `ClientOptimisticSend.questionSettled`). A question the node
/// no longer holds or lets this client read is `None`, never settled.
pub async fn observe_question(
    core: &ClientRuntime,
    request: &QuestionObservationRequest,
) -> Result<Option<QuestionObservation>> {
    anyhow::ensure!(
        request.client_did == core.node_identity().did(),
        "the question reader changed"
    );
    anyhow::ensure!(
        !request.question_id.trim().is_empty(),
        "a question is required"
    );
    let question = match gents_session::operations::question::get(
        &question_read_access(core, &request.node_did)?,
        &request.question_id,
    )
    .await
    {
        Ok(question) => question,
        Err(QuestionOperationError::Missing) => return Ok(None),
        Err(error) => return Err(gents_store::client_error::question_operation_failure(error)),
    };
    anyhow::ensure!(
        question.node_did == request.node_did,
        "question belongs to another runtime"
    );
    Ok(Some(question_observation(&question)))
}

/// Prepares a signed reply to `question_id` on `node_did` using the shared
/// `gents_session::operations::question::prepare_reply` owner.
pub(super) async fn prepare_question_reply(
    core: &ClientRuntime,
    node_did: &str,
    question_id: Option<&str>,
    session_id: Option<&str>,
    agent_did: Option<&str>,
    answer: &QuestionResponse,
) -> Result<PreparedQuestionReply> {
    let question_id = question_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow::anyhow!("a question id is required to send an answer"))?;
    let session_id = session_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow::anyhow!("a session id is required to send an answer"))?;
    let question = load_question_for_reply(core, node_did, question_id).await?;
    anyhow::ensure!(
        question.node_did == node_did,
        "question belongs to another runtime"
    );
    anyhow::ensure!(
        question.session_id.as_deref() == Some(session_id),
        "question belongs to another session"
    );
    if let Some(agent_did) = agent_did.map(str::trim).filter(|id| !id.is_empty()) {
        anyhow::ensure!(
            question.reply_agent_did.as_deref() == Some(agent_did),
            "question belongs to another agent"
        );
    }
    gents_session::operations::question::prepare_reply(&question, answer.clone())
        .map_err(gents_store::client_error::question_operation_failure)
}

async fn load_question_for_reply(
    core: &ClientRuntime,
    node_did: &str,
    question_id: &str,
) -> Result<gents_protocol::operations::question::QuestionView> {
    let store = core.stores().snapshot(node_did);
    if let Some(row) = store
        .questions
        .iter()
        .find(|row| row.doc_id == question_id && row.node_did == node_did)
    {
        return protocol_view_from_row(row);
    }
    gents_session::operations::question::get(&question_read_access(core, node_did)?, question_id)
        .await
        .map_err(gents_store::client_error::question_operation_failure)
}

fn protocol_view_from_row(
    row: &QuestionRow,
) -> Result<gents_protocol::operations::question::QuestionView> {
    Ok(gents_protocol::operations::question::QuestionView {
        question: Question::from_payload(&row.question)?,
        question_hash: gents_session::session::question::question_hash(&row.question),
        doc_id: row.doc_id.clone(),
        node_did: row.node_did.clone(),
        asker_did: row.asker_did.clone(),
        addressee_did: row.addressee_did.clone(),
        status: row.status.clone(),
        title: row.title.clone(),
        session_id: row.session_id.clone(),
        request_id: row.request_id.clone(),
        reply_agent_did: row.reply_agent_did.clone(),
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
        answer: None,
    })
}

pub(crate) fn question_observation(
    question: &gents_protocol::operations::question::QuestionView,
) -> QuestionObservation {
    let view = QuestionView::from(question);
    QuestionObservation {
        terminal: question_settled(
            view.answered,
            view.status == gents_session::session::question::QuestionStatus::Withdrawn.as_str(),
        ),
        question: view,
    }
}

/// Lean `ClientOptimisticSend.questionSettled`.
pub(crate) fn question_settled(answered: bool, withdrawn: bool) -> bool {
    answered || withdrawn
}

#[cfg(test)]
mod conformance {
    #[test]
    fn generated_question_settled_cases_match_the_observation() {
        gents_lean_vocab::families::client_optimistic_send_question_settled::replay(|input| {
            super::question_settled(input.answered, input.withdrawn)
        });
    }
}
