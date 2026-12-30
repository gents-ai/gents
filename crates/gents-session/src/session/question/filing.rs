use anyhow::{Context, Result};
use serde_json::Value;

use gents_protocol::question::Question;
use gents_protocol::row::QuestionRow;
use gents_protocol::schemas::QUESTION_NAME;
use gents_store::config_client::ConfigAccess;

use super::QuestionStatus;

/// One question the access's Agent asks. The asker is the access's actor,
/// and a reply is sent to that Agent in `session_id`.
#[derive(Clone, Copy)]
pub struct FileQuestion<'a> {
    pub node_did: &'a str,
    pub addressee_did: &'a str,
    pub session_id: &'a str,
    pub request_id: &'a str,
    pub request_doc_id: &'a str,
    pub title: &'a str,
    pub question: &'a Question,
    /// `None` for `ask`, where asking again returns the first question.
    pub occasion: Option<Occasion<'a>>,
}

/// Separates filings of the same text in one request. `scope` names what
/// files them, such as the tool call of an MCP task, and `ordinal` counts
/// that scope's filings. The scope is part of the question's key, so
/// `withdraw_open` reaches the questions of one scope and of no other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Occasion<'a> {
    pub scope: &'a str,
    pub ordinal: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filing {
    Asked,
    AlreadyAsked,
}

impl Filing {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Asked => "asked",
            Self::AlreadyAsked => "already_asked",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawal {
    Withdrawn,
    /// Already answered or withdrawn: nothing changed.
    Closed,
}

/// File `filing` as an open question addressed to `addressee_did`. Filing the
/// same question again in the same request and occasion returns the first.
pub async fn file(
    access: &ConfigAccess,
    filing: FileQuestion<'_>,
) -> Result<(Filing, QuestionRow)> {
    let asker = access
        .actor_did()
        .context("a question is asked by a signing Agent")?;
    let title = filing.title.trim();
    anyhow::ensure!(!title.is_empty(), "title must not be empty");
    filing.question.validate()?;
    let question = serde_json::to_string(filing.question).context("serialize question")?;
    let key = question_key(
        &asker,
        filing.session_id,
        filing.request_doc_id,
        filing.request_id,
        title,
        &question,
        filing.occasion,
    )?;
    if let Some(row) = load_by_key(access, &key).await? {
        return Ok((Filing::AlreadyAsked, row));
    }
    let now = chrono::Utc::now().to_rfc3339();
    let mutation = {
        use gents_protocol::document_query::{fields::question as fields, Create, Input};
        Create::new(
            Input::new()
                .set(fields::QUESTION_KEY, &key)
                .set(fields::NODE_DID, filing.node_did)
                .set(fields::ASKER_DID, &asker)
                .set(fields::ADDRESSEE_DID, filing.addressee_did)
                .set(fields::STATUS, QuestionStatus::Open.as_str())
                .set(fields::TITLE, title)
                .set(fields::QUESTION, &question)
                .set(fields::SESSION_ID, filing.session_id)
                .set(fields::REQUEST_ID, filing.request_id)
                .set(fields::REPLY_AGENT_DID, &asker)
                .set(fields::CREATED_AT, &now)
                .set(fields::UPDATED_AT, &now),
        )
        .returning(gents_protocol::document_query::Selection::doc_id())
        .render()
    };
    let recipient = identity::Did::new(filing.addressee_did)?;
    let created = access
        .transact_write("question.ask", |txn| {
            let mutation = &mutation;
            let recipient = &recipient;
            Box::pin(async move {
                let value = txn.run(mutation).await?;
                let doc = gents_store::graphql::created_doc_id(&value, QUESTION_NAME)?;
                txn.add_actor_relationship(QUESTION_NAME, &doc, "recipient", recipient)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await;
    let outcome = if created.is_ok() {
        Filing::Asked
    } else {
        Filing::AlreadyAsked
    };
    match (load_by_key(access, &key).await?, created) {
        (Some(row), _) => Ok((outcome, row)),
        (None, Err(error)) => Err(error.context("ask")),
        (None, Ok(_)) => Err(anyhow::anyhow!("the asked Question cannot be read back")),
    }
}

/// Lean `Question.step? .withdraw`: the status a withdrawal leaves, or `None`
/// when the question is closed (or its status unknown) and nothing changes.
pub(crate) fn withdrawn_from(status: &str) -> Option<QuestionStatus> {
    match QuestionStatus::parse(status)? {
        QuestionStatus::Open => Some(QuestionStatus::Withdrawn),
        QuestionStatus::Answered | QuestionStatus::Withdrawn => None,
    }
}

/// The asker withdraws its open question `doc_id`. A question already
/// answered or withdrawn is left as it is and reported closed.
pub async fn withdraw(access: &ConfigAccess, doc_id: &str) -> Result<Withdrawal> {
    let asker = access
        .actor_did()
        .context("a question is withdrawn by the Agent that asked it")?;
    let query = {
        use gents_protocol::document_query::{fields::question as fields, Filter, Query};
        Query::select(question_selection())
            .filter(Filter::eq(fields::DOC_ID, doc_id))
            .limit(1)
            .render()
    };
    let row = rows(access, &query)
        .await?
        .pop()
        .with_context(|| format!("question {doc_id} is not readable"))?;
    withdraw_row(access, &asker, &row).await
}

/// The asker withdraws every open question it filed in `request_id` under
/// the occasion scope `scope`; returns how many it withdrew. A question
/// another scope filed in the same request, whatever its title, is left open.
pub async fn withdraw_open(access: &ConfigAccess, request_id: &str, scope: &str) -> Result<usize> {
    let asker = access
        .actor_did()
        .context("a question is withdrawn by the Agent that asked it")?;
    let query = {
        use gents_protocol::document_query::{fields::question as fields, Filter, Query};
        Query::select(question_selection())
            .filter(Filter::eq(fields::REQUEST_ID, request_id))
            .filter(Filter::eq(fields::ASKER_DID, &asker))
            .filter(Filter::eq(fields::STATUS, QuestionStatus::Open.as_str()))
            .render()
    };
    let filed_by_scope = scope_key_prefix(request_id, scope);
    let mut withdrawn = 0;
    for row in rows(access, &query).await? {
        if row.question_key.starts_with(&filed_by_scope)
            && withdraw_row(access, &asker, &row).await? == Withdrawal::Withdrawn
        {
            withdrawn += 1;
        }
    }
    Ok(withdrawn)
}

async fn withdraw_row(access: &ConfigAccess, asker: &str, row: &QuestionRow) -> Result<Withdrawal> {
    anyhow::ensure!(
        row.asker_did == asker,
        "only the Agent that asked a question withdraws it"
    );
    let Some(after) = withdrawn_from(&row.status) else {
        return Ok(Withdrawal::Closed);
    };
    let doc_id = row.doc_id.as_str();
    access
        .transact_write("question.withdraw", |txn| {
            Box::pin(async move {
                let mutation = {
                    use gents_protocol::document_query::{
                        fields::question as fields, Filter, Input, Update,
                    };
                    Update::matching(
                        Filter::eq(fields::DOC_ID, doc_id)
                            .and(Filter::eq(fields::STATUS, QuestionStatus::Open.as_str())),
                        Input::new()
                            .set(fields::STATUS, after.as_str())
                            .set(fields::UPDATED_AT, chrono::Utc::now().to_rfc3339()),
                    )
                    .render()
                };
                let response = txn.run(&mutation).await?;
                let changed = response
                    .pointer(&format!("/data/update_{QUESTION_NAME}"))
                    .and_then(Value::as_array)
                    .is_some_and(|rows| !rows.is_empty());
                Ok::<_, anyhow::Error>(if changed {
                    Withdrawal::Withdrawn
                } else {
                    Withdrawal::Closed
                })
            })
        })
        .await
}

fn question_selection(
) -> gents_protocol::document_query::Selection<gents_protocol::document_query::fields::question::Doc>
{
    use gents_protocol::document_query::{fields::question as fields, Selection};
    Selection::all().field(fields::DOC_ID)
}

fn short_digest(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn scope_key_prefix(request_id: &str, scope: &str) -> String {
    format!("{request_id}:question:{}:", short_digest(scope.as_bytes()))
}

fn question_key(
    asker_did: &str,
    session_id: &str,
    request_doc_id: &str,
    request_id: &str,
    title: &str,
    question: &str,
    occasion: Option<Occasion<'_>>,
) -> Result<String> {
    Ok(match occasion {
        None => format!(
            "{request_id}:question:{}",
            short_digest(
                &serde_json::to_vec(&(asker_did, session_id, request_doc_id, title, question))
                    .context("digest question")?
            )
        ),
        Some(Occasion { scope, ordinal }) => format!(
            "{}{}",
            scope_key_prefix(request_id, scope),
            short_digest(
                &serde_json::to_vec(&(
                    asker_did,
                    session_id,
                    request_doc_id,
                    title,
                    question,
                    ordinal,
                ))
                .context("digest question")?
            )
        ),
    })
}

async fn load_by_key(access: &ConfigAccess, key: &str) -> Result<Option<QuestionRow>> {
    let query = {
        use gents_protocol::document_query::{fields::question as fields, Filter, Query};
        Query::select(question_selection())
            .filter(Filter::eq(fields::QUESTION_KEY, key))
            .limit(2)
            .render()
    };
    let mut found = rows(access, &query).await?;
    anyhow::ensure!(found.len() < 2, "question_key names more than one Question");
    Ok(found.pop())
}

async fn rows(
    access: &ConfigAccess,
    query: &gents_protocol::document_query::Rendered,
) -> Result<Vec<QuestionRow>> {
    let response = access.read(query).await?;
    serde_json::from_value(response["data"][QUESTION_NAME].clone()).context("decode Question")
}

#[cfg(test)]
mod conformance {
    use super::withdrawn_from;

    #[test]
    fn a_withdrawal_leaves_the_status_the_model_says() {
        use gents_lean_vocab::families::question_contracts_withdraw as family;
        family::replay(|input| family::WithdrawOutput {
            after: withdrawn_from(&input.status).map(|status| status.as_str().to_owned()),
        });
    }
}
