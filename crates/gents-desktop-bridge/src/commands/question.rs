use crate::client_runtime::ClientRuntime;
use anyhow::Result;
use gents_protocol::operations::question::QuestionOperationError;

use super::super::types::{QuestionObservation, QuestionObservationRequest, QuestionView};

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
        &core.operator_access(&request.node_did)?,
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
