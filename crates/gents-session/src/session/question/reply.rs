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
            skip: reply.answer.skip,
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
        node_permission: acp::nac::NodePermission::DocumentRead,
    }
}

#[cfg(feature = "embedded-node")]
fn is_permission_observation_unavailable(
    error: &gents_store::config_client::ConfigClientError,
) -> bool {
    matches!(
        error,
        gents_store::config_client::ConfigClientError::PermissionObservationMissing
            | gents_store::config_client::ConfigClientError::TransactionAuthorizationUnsupported
    )
}

async fn question_provenance_authentic(
    signer: &ConfigAccess,
    txn: &ConfigApplyTxn<'_>,
    row: &QuestionRow,
) -> Result<bool> {
    if row.reply_agent_did.as_deref() != Some(row.asker_did.as_str()) {
        return Ok(false);
    }
    match signer {
        #[cfg(feature = "embedded-node")]
        ConfigAccess::Local(_) => {
            let owners = txn
                .document_owners(QUESTION_NAME, std::slice::from_ref(&row.doc_id))
                .await?;
            Ok(owners
                .into_iter()
                .find(|observed| observed.doc_id == row.doc_id && observed.visible)
                .and_then(|observed| observed.owner)
                .is_some_and(|owner| owner.as_str() == row.asker_did))
        }
        ConfigAccess::Graphql(_) => {
            let owners = txn
                .document_owners(QUESTION_NAME, std::slice::from_ref(&row.doc_id))
                .await?;
            let self_owned = owners
                .iter()
                .any(|observed| observed.doc_id == row.doc_id && observed.owner.is_some());
            if self_owned {
                return Ok(false);
            }
            let signers = gents_store::provenance::document_signers(signer, &row.doc_id).await?;
            Ok(signers.created.as_deref() == Some(row.asker_did.as_str()))
        }
    }
}

/// The `_docID`s among `rows` whose native ACP owner / genesis creator matches
/// `asker_did` and `reply_agent_did`.
pub(crate) async fn authentic_question_doc_ids(
    access: &ConfigAccess,
    rows: &[QuestionRow],
) -> Result<rapidhash::RapidHashSet<String>> {
    let candidates: Vec<&QuestionRow> = rows
        .iter()
        .filter(|row| row.reply_agent_did.as_deref() == Some(row.asker_did.as_str()))
        .collect();
    if candidates.is_empty() {
        return Ok(rapidhash::RapidHashSet::default());
    }
    let doc_ids: Vec<String> = candidates.iter().map(|row| row.doc_id.clone()).collect();
    let owners = access
        .transact_readonly("question.provenance", |txn| {
            let doc_ids = &doc_ids;
            Box::pin(async move {
                Ok::<_, anyhow::Error>(txn.document_owners(QUESTION_NAME, doc_ids).await?)
            })
        })
        .await?;
    let observed_by_id: rapidhash::RapidHashMap<String, (bool, Option<String>)> = owners
        .into_iter()
        .map(|observed| {
            (
                observed.doc_id,
                (
                    observed.visible,
                    observed.owner.map(|did| did.as_str().to_owned()),
                ),
            )
        })
        .collect();
    match access {
        #[cfg(feature = "embedded-node")]
        ConfigAccess::Local(_) => Ok(candidates
            .into_iter()
            .filter(|row| {
                observed_by_id
                    .get(&row.doc_id)
                    .is_some_and(|(visible, owner)| {
                        *visible && owner.as_deref() == Some(row.asker_did.as_str())
                    })
            })
            .map(|row| row.doc_id.clone())
            .collect()),
        ConfigAccess::Graphql(_) => {
            let eligible: Vec<&QuestionRow> = candidates
                .into_iter()
                .filter(|row| {
                    observed_by_id
                        .get(&row.doc_id)
                        .is_some_and(|(visible, owner)| {
                            *visible
                                && owner
                                    .as_deref()
                                    .is_none_or(|owner| owner == row.asker_did.as_str())
                        })
                })
                .collect();
            if eligible.is_empty() {
                return Ok(rapidhash::RapidHashSet::default());
            }
            let eligible_ids: Vec<String> = eligible.iter().map(|row| row.doc_id.clone()).collect();
            let creators =
                gents_store::provenance::document_creators(access, &eligible_ids).await?;
            Ok(eligible
                .into_iter()
                .filter(|row| {
                    creators.get(&row.doc_id).map(String::as_str) == Some(row.asker_did.as_str())
                })
                .map(|row| row.doc_id.clone())
                .collect())
        }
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
    let observed = signer
        .transact_readonly("question.submit_check", |txn| {
            let query = &query;
            Box::pin(async move {
                let response = txn.run(query).await?;
                let mut found: Vec<QuestionRow> =
                    serde_json::from_value(response["data"][QUESTION_NAME].clone())
                        .context("decode Question")?;
                let Some(row) = found.pop() else {
                    return Ok::<_, anyhow::Error>(None);
                };
                let authentic = question_provenance_authentic(signer, txn, &row).await?;
                Ok(Some((row, authentic)))
            })
        })
        .await?;
    let Some((row, authentic)) = observed else {
        return Ok(SubmitCheck::NotAQuestion);
    };
    let refusal = |reason: &str| Ok(SubmitCheck::Refused(reason.to_owned()));
    if !authentic {
        return refusal(Refusal::Unrouted.describe());
    }
    if QuestionStatus::parse(&row.status) != Some(QuestionStatus::Open) {
        return refusal(Refusal::Closed.describe());
    }
    if row.node_did != node_did
        || row.asker_did != agent_did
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

/// Submit's refusal of a reply whose source is no question the signer can
/// read.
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
    let question_owners = txn
        .document_owners(QUESTION_NAME, std::slice::from_ref(&question.doc_id))
        .await?;
    let question_authentic = question_owners
        .into_iter()
        .find(|observed| observed.doc_id == question.doc_id && observed.visible)
        .and_then(|observed| observed.owner)
        .is_some_and(|owner| {
            owner.as_str() == question.asker_did
                && question.reply_agent_did.as_deref() == Some(owner.as_str())
        });
    let authenticated =
        gents_store::identity::request_receipt::verify_request_receipt_signature(&record).is_ok();
    let signer = record.admission_signer_did.clone().unwrap_or_default();
    let routed = authenticated
        && question_authentic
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
            .filter(Filter::eq(fields::QUESTION_ID, &question.doc_id))
            .render()
    };
    let response = txn.run_local_response(&query).await?;
    let answers = rows::<QuestionAnswerRow>(&response, QUESTION_ANSWER_NAME)?;
    let answer_doc_ids: Vec<String> = answers.iter().map(|row| row.doc_id.clone()).collect();
    let authentic_answer_owners: rapidhash::RapidHashSet<String> = if answer_doc_ids.is_empty() {
        rapidhash::RapidHashSet::default()
    } else {
        txn.document_owners(QUESTION_ANSWER_NAME, &answer_doc_ids)
            .await?
            .into_iter()
            .filter(|observed| {
                observed.visible
                    && observed.owner.as_ref().map(identity::Did::as_str)
                        == Some(question.asker_did.as_str())
            })
            .map(|observed| observed.doc_id)
            .collect()
    };
    let answers: Vec<QuestionAnswerRow> = answers
        .into_iter()
        .filter(|row| {
            row.question_doc_id == question.doc_id && authentic_answer_owners.contains(&row.doc_id)
        })
        .collect();
    let replay = matches!(answers.as_slice(), [held]
        if held.answerer_did == signer
            && held.reply_request_doc_id.as_deref() == Some(request.doc_id.as_str()));
    if replay {
        return Ok(());
    }
    let subject = identity::Did::new(&signer)?;
    let may_answer = match txn
        .actor_holds_document_permission(
            &subject,
            QUESTION_NAME,
            std::slice::from_ref(&question.doc_id),
            answer_permission(),
        )
        .await
    {
        Ok(allowed) => Some(allowed),
        Err(error) if is_permission_observation_unavailable(&error) => None,
        Err(error) => return Err(error.into()),
    };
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
                .set(fields::QUESTION_ID, &question.doc_id)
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
