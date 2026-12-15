use anyhow::{Context, Result};
use gents_protocol::question::{Question, QuestionResponse};
use gents_protocol::request_input::RequestInput;
use gents_protocol::row::{AgentRequest, AgentRequestRow, QuestionAnswerRow, QuestionRow};
use gents_protocol::schemas::{QUESTION_ANSWER_NAME, QUESTION_NAME};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::graphql::{rows, single_mutation_document};

use super::QuestionStatus;

/// Why the claim of a reply to a question refused it (Lean
/// `Question.Reply.Refusal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    Unrouted,
    Asker,
    AccessUnavailable,
    NotRecipient,
    NotAccepted,
    Closed,
}

impl Refusal {
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::Unrouted => {
                "the reply does not reach the session and Agent the question was asked from"
            }
            Self::Asker => "the asker cannot answer its own question",
            Self::AccessUnavailable => "the signer's permission on the question is unavailable",
            Self::NotRecipient => "the signer may not answer this question",
            Self::NotAccepted => {
                "the reply's response does not fit the question, or its text is not that response"
            }
            Self::Closed => "the question is already answered or withdrawn",
        }
    }
}

/// The response a reply carries for `question`: its structured response,
/// when it names this question as filed.
fn response_of(input: &RequestInput, question: &QuestionRow) -> Option<QuestionResponse> {
    input
        .question_reply
        .as_ref()
        .filter(|reply| {
            reply.source_doc_id == question.doc_id
                && reply.question_hash == question_hash(&question.question)
        })
        .map(|reply| QuestionResponse {
            option_ids: reply.answer.option_ids.clone(),
            free_text: reply.answer.free_text.clone(),
            skip: reply.answer.skip.unwrap_or(false),
        })
}

/// Lean `Question.Reply.claim`'s `accepted`: the reply's response names this
/// question as filed, the question accepts it, and the signed content is its
/// rendering.
fn accepted(input: &RequestInput, content: &str, question: &QuestionRow) -> bool {
    let Some(response) = response_of(input, question) else {
        return false;
    };
    Question::from_payload(&question.question)
        .and_then(|asked| asked.reply_content(&question.title, &response))
        .is_ok_and(|rendered| rendered == content)
}

/// The hash a reply names to show which question it answers.
pub fn question_hash(question: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(question.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(feature = "embedded-node")]
fn answer_permission() -> defra_node::DocumentAccessMode {
    defra_node::DocumentAccessMode::Named {
        permission: "answer".into(),
        node_permission: acp::nac::NodePermission::DocumentUpdate,
    }
}

/// What submit decides about a client's reply that names a source document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubmitCheck {
    /// The source is no question the signer can read.
    NotAQuestion,
    Admitted,
    Refused(String),
}

/// Where a reply is sent: its node, Agent and session.
pub(crate) struct ReplyRoute<'a> {
    pub(crate) node_did: &'a str,
    pub(crate) agent_did: &'a str,
    pub(crate) session_id: &'a str,
}

/// Submit's check of a client's reply to a question, reading as the signer.
/// A signer other than the asker reads a question exactly when it may answer
/// it (Lean `Identity.QuestionAccess.reading_a_question_is_answering_it_here`),
/// so the read is the permission observation. The claim stays the authority;
/// this refuses early what the claim would refuse.
pub(crate) async fn check_submit(
    signer: &ConfigAccess,
    question_id: &str,
    route: ReplyRoute<'_>,
    input: &RequestInput,
    content: &str,
) -> Result<SubmitCheck> {
    let ReplyRoute {
        node_did,
        agent_did,
        session_id,
    } = route;
    let query = {
        use gents_protocol::document_query::{
            fields::question as fields, Filter, Query, Selection,
        };
        Query::select(Selection::all().field(fields::DOC_ID))
            .filter(Filter::eq(fields::DOC_ID, question_id))
            .render()
    };
    let response = signer.read(&query).await?;
    let mut found: Vec<QuestionRow> =
        serde_json::from_value(response["data"][QUESTION_NAME].clone())
            .context("decode Question")?;
    let Some(row) = found.pop() else {
        return Ok(SubmitCheck::NotAQuestion);
    };
    let refusal = |reason: &str| Ok(SubmitCheck::Refused(reason.to_owned()));
    if QuestionStatus::parse(&row.status) != Some(QuestionStatus::Open) {
        return refusal(Refusal::Closed.describe());
    }
    if row.node_did != node_did
        || row.reply_agent_did.as_deref() != Some(agent_did)
        || row.session_id.as_deref() != Some(session_id)
    {
        return refusal(Refusal::Unrouted.describe());
    }
    if !accepted(input, content, &row) {
        return refusal(Refusal::NotAccepted.describe());
    }
    Ok(SubmitCheck::Admitted)
}

/// Submit's refusal of a reply carrying a question response whose source is
/// neither a question nor a mailbox item the signer can read.
pub(crate) const NO_QUESTION_TO_ANSWER: &str = "there is no question you can answer with this id";

/// The claim of a reply to a core question (Lean `Question.Reply.claim`).
/// The claim reads no clock: `claimed_at` is the claim's own timestamp.
#[cfg(feature = "embedded-node")]
pub(crate) async fn claim_reply_in_txn(
    txn: &ConfigApplyTxn<'_>,
    request: &AgentRequest,
    claimed_at: &str,
) -> Result<()> {
    if request.execution_origin.as_deref() != Some("interactive") {
        return Ok(());
    }
    let Some(source) = request.caused_by_source_doc_id.as_deref() else {
        return Ok(());
    };
    let query = {
        use gents_protocol::document_query::{
            fields::question as fields, Filter, Query, Selection,
        };
        Query::select(Selection::all().field(fields::DOC_ID))
            .filter(Filter::eq(fields::DOC_ID, source))
            .render()
    };
    let response = txn.run_local_response(&query).await?;
    let Some(question) = rows::<QuestionRow>(&response, QUESTION_NAME)?
        .into_iter()
        .next()
    else {
        return Ok(());
    };
    let refuse = |refusal: Refusal| {
        anyhow::Error::from(crate::request::lifecycle::ClaimAdmissionError::Refused {
            owner: "question",
            subject: question.doc_id.clone(),
            reason: refusal.describe().to_owned(),
        })
    };
    let query = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, Filter, Query, Selection,
        };
        Query::select(Selection::owned(
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
        ))
        .filter(Filter::eq(fields::DOC_ID, &request.doc_id))
        .render()
    };
    let response = txn.run_local_response(&query).await?;
    let record = rows::<AgentRequestRow>(&response, "AgentRequest")?
        .into_iter()
        .next()
        .context("question reply request disappeared")?;
    let authenticated =
        gents_store::identity::request_receipt::verify_request_receipt_signature(&record).is_ok();
    let signer = record.admission_signer_did.clone().unwrap_or_default();
    let routed = authenticated
        && !request.doc_id.is_empty()
        && !signer.is_empty()
        && request.node_did == question.node_did
        && question
            .request_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
        && question.session_id.as_deref() == Some(request.session_id.as_str())
        && question.reply_agent_did.as_deref() == Some(request.agent_did.as_str());
    if !routed {
        return Err(refuse(Refusal::Unrouted));
    }
    if signer == question.asker_did {
        return Err(refuse(Refusal::Asker));
    }
    let query = {
        use gents_protocol::document_query::{
            fields::question_answer as fields, Filter, Query, Selection,
        };
        Query::select(Selection::all().field(fields::DOC_ID))
            .filter(Filter::eq(fields::QUESTION_DOC_ID, &question.doc_id))
            .render()
    };
    let response = txn.run_local_response(&query).await?;
    let answers = rows::<QuestionAnswerRow>(&response, QUESTION_ANSWER_NAME)?;
    let replay = matches!(answers.as_slice(), [held]
        if held.answerer_did == signer
            && held.reply_request_doc_id.as_deref() == Some(request.doc_id.as_str()));
    if replay {
        return Ok(());
    }
    let subject = identity::Did::new(&signer)?;
    let may_answer = txn
        .actor_holds_document_permission(
            &subject,
            QUESTION_NAME,
            std::slice::from_ref(&question.doc_id),
            answer_permission(),
        )
        .await
        .ok();
    match may_answer {
        None => return Err(refuse(Refusal::AccessUnavailable)),
        Some(false) => return Err(refuse(Refusal::NotRecipient)),
        Some(true) => {}
    }
    if !accepted(&request.input, &request.content, &question) {
        return Err(refuse(Refusal::NotAccepted));
    }
    if QuestionStatus::parse(&question.status) != Some(QuestionStatus::Open) || !answers.is_empty()
    {
        return Err(refuse(Refusal::Closed));
    }
    let mutation = {
        use gents_protocol::document_query::{fields::question as fields, Filter, Input, Update};
        Update::matching(
            Filter::eq(fields::DOC_ID, &question.doc_id)
                .and(Filter::eq(fields::STATUS, QuestionStatus::Open.as_str())),
            Input::new()
                .set(fields::STATUS, QuestionStatus::Answered.as_str())
                .set(fields::UPDATED_AT, claimed_at),
        )
        .render()
    };
    let response = txn.run_local_response(&mutation).await?;
    if single_mutation_document(&response, &format!("update_{QUESTION_NAME}"))?.is_none() {
        return Err(refuse(Refusal::Closed));
    }
    let answer = serde_json::to_string(
        &response_of(&request.input, &question).context("accepted reply has a response")?,
    )
    .context("serialize answer")?;
    let mutation = {
        use gents_protocol::document_query::{
            fields::question_answer as fields, Create, Input, Selection,
        };
        Create::new(
            Input::new()
                .set(fields::QUESTION_DOC_ID, &question.doc_id)
                .set(fields::ANSWERER_DID, &signer)
                .set(fields::ANSWER, &answer)
                .set(fields::QUESTION_HASH, question_hash(&question.question))
                .set(fields::REPLY_REQUEST_DOC_ID, &request.doc_id)
                .set(fields::CREATED_AT, claimed_at),
        )
        .returning(Selection::doc_id())
        .render()
    };
    let response = txn.run_local_response(&mutation).await?;
    let created = single_mutation_document(&response, &format!("create_{QUESTION_ANSWER_NAME}"))?
        .and_then(|row| row["_docID"].as_str())
        .context("question answer was not created")?
        .to_owned();
    let mut readers = std::collections::BTreeSet::from([subject.as_str().to_owned()]);
    readers.extend(
        txn.committed_document_relationships(QUESTION_NAME, &question.doc_id)
            .await?
            .into_iter()
            .filter(|relationship| {
                relationship.relation == "recipient" && relationship.subject.starts_with("did:")
            })
            .map(|relationship| relationship.subject),
    );
    for reader in readers {
        txn.add_actor_relationship(
            QUESTION_ANSWER_NAME,
            &created,
            "recipient",
            &identity::Did::new(&reader)?,
        )
        .await?;
    }
    Ok(())
}
