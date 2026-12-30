use gents_protocol::question::Question;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::{AgentRequestRow, QuestionRow};
use gents_protocol::schemas::QUESTION_NAME;

use super::QuestionStatus;

/// The open required questions `parent` asked that hold its continuation.
/// The caller supplies the canonical parent selected by the request owner.
pub fn awaiting_question_ids(questions: &[QuestionRow], parent: &AgentRequestRow) -> Vec<String> {
    let completed = parent.lifecycle_state == Some(RequestLifecycleState::Completed);
    let mut ids: Vec<String> = questions
        .iter()
        .filter(|row| {
            let Some(status) = QuestionStatus::parse(&row.status) else {
                return false;
            };
            let Ok(question) = Question::from_payload(&row.question) else {
                return false;
            };
            !question.optional
                && status == QuestionStatus::Open
                && asked_by(row, parent)
                && completed
        })
        .map(|row| row.doc_id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

fn asked_by(row: &QuestionRow, parent: &AgentRequestRow) -> bool {
    row.request_id.as_deref() == Some(parent.request_id.as_str())
        && parent.node_did.as_deref() == Some(row.node_did.as_str())
        && row.session_id.is_some()
        && row.session_id == parent.session_id
        && parent.agent_did.as_deref() == Some(row.asker_did.as_str())
        && row.reply_agent_did.is_some()
        && row.reply_agent_did == parent.agent_did
}

pub async fn required_question_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    parent: &AgentRequestRow,
) -> anyhow::Result<bool> {
    if parent.lifecycle_state != Some(RequestLifecycleState::Completed) {
        return Ok(false);
    }
    let Some(agent_did) = parent
        .agent_did
        .as_deref()
        .filter(|did| !did.trim().is_empty())
    else {
        return Ok(false);
    };
    let rendered = {
        use gents_protocol::document_query::{
            fields::question as fields, Filter, Query, Selection,
        };
        Query::select(Selection::all().field(fields::DOC_ID))
            .filter(Filter::eq(
                fields::NODE_DID,
                parent.node_did.as_deref().unwrap_or_default(),
            ))
            .filter(Filter::eq(fields::REQUEST_ID, &parent.request_id))
            .filter(Filter::eq(fields::STATUS, QuestionStatus::Open.as_str()))
            .render()
    };
    let response = txn.run(&rendered).await?;
    let response = query::QueryResponse::success(
        response
            .get("data")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
    );
    let questions = gents_store::graphql::rows::<QuestionRow>(&response, QUESTION_NAME)?;
    let candidates = awaiting_question_ids(&questions, parent);
    if candidates.is_empty() {
        return Ok(false);
    }
    let owners = txn.document_owners(QUESTION_NAME, &candidates).await?;
    Ok(owners.into_iter().any(|observed| {
        observed.visible && observed.owner.as_ref().map(identity::Did::as_str) == Some(agent_did)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_question_holds_its_request_as_the_model_says() {
        use gents_lean_vocab::families::question_contracts_awaiting as family;
        family::replay(|case| {
            let shape = &case.shape;
            let question = json!({
                "prompt": "Choose a plan",
                "optional": shape.optional,
                "multi_select": shape.multi_select,
                "allow_free_text": shape.free_text,
                "options": (0..shape.prompts.len())
                    .map(|index| json!({"id": index.to_string(), "label": index.to_string()}))
                    .collect::<Vec<_>>(),
            })
            .to_string();
            let parent = AgentRequestRow {
                doc_id: Some("physical-parent".into()),
                request_id: "parent".into(),
                node_did: Some("node".into()),
                requester_did: Some("person".into()),
                agent_did: Some("worker".into()),
                session_id: Some("chat".into()),
                lifecycle_state: Some(if case.completed {
                    RequestLifecycleState::Completed
                } else {
                    RequestLifecycleState::Interrupted
                }),
                ..Default::default()
            };
            let asked = QuestionRow {
                doc_id: "question".into(),
                question_key: "question".into(),
                node_did: "node".into(),
                asker_did: "worker".into(),
                addressee_did: "someone else".into(),
                status: case.status.clone(),
                title: "Plan".into(),
                question,
                session_id: Some("chat".into()),
                request_id: Some("parent".into()),
                reply_agent_did: Some("worker".into()),
                created_at: "2030-01-01T00:00:00Z".into(),
                updated_at: None,
            };
            let elsewhere: [fn(&mut QuestionRow); 4] = [
                |row| row.node_did = "other".into(),
                |row| row.session_id = Some("other".into()),
                |row| row.request_id = Some("other".into()),
                |row| row.reply_agent_did = Some("other".into()),
            ];
            let observed: Vec<bool> = if case.same_request {
                vec![!awaiting_question_ids(&[asked], &parent).is_empty()]
            } else {
                elsewhere
                    .iter()
                    .map(|change| {
                        let mut row = asked.clone();
                        change(&mut row);
                        !awaiting_question_ids(&[row], &parent).is_empty()
                    })
                    .collect()
            };
            assert!(
                observed.iter().all(|waiting| *waiting == observed[0]),
                "{case:?}: {observed:?}"
            );
            family::WaitOutput {
                waiting: observed[0],
            }
        });
    }
}
