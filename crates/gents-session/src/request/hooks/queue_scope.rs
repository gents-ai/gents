use std::sync::Arc;

use anyhow::Context;
use gents_protocol::goal::RequestAssignmentScope;
use gents_protocol::request_input::GoalAssignmentInput;
use gents_protocol::row::AgentRequestRow;
use gents_store::config_client::ConfigRead;
use gents_store::graphql::escape_graphql_string;
use rapidhash::{RapidHashMap, RapidHashSet};

/// The selection of a session's request rows that every request-ancestry
/// owner reads.
pub fn session_request_fields() -> String {
    format!(
        "{} failure_reason superseded_by_request superseded_by_request_doc_id",
        gents_protocol::request_admission::SIGNED_REQUEST_FIELDS
    )
}

/// Every request row of one owner/session, newest first.
pub async fn load_session_request_rows<R>(
    txn: &R,
    node_did: &str,
    session_id: &str,
) -> anyhow::Result<Vec<AgentRequestRow>>
where
    R: ConfigRead,
{
    let fields = session_request_fields();
    let escaped_did = escape_graphql_string(node_did);
    let escaped_session = escape_graphql_string(session_id);
    let response = txn
        .execute_read(&format!(
            r#"{{ AgentRequest(filter: {{
        node_did: {{ _eq: "{escaped_did}" }}, filed_under: {{ node_did: {{ _eq: "{escaped_did}" }}, session_id: {{ _eq: "{escaped_session}" }} }}, session_id: {{ _eq: "{escaped_session}" }}
    }}, order: [{{ created_at: DESC }}, {{ request_id: DESC }}]) {{ {fields} }} }}"#
        ))
        .await?;
    serde_json::from_value(
        response
            .pointer("/data/AgentRequest")
            .cloned()
            .context("request query omitted rows")?,
    )
    .map_err(Into::into)
}

/// One owner/session's request rows as core read them, indexed by physical
/// document. A row of another owner or session, or without a document ID,
/// is kept but not indexed.
#[derive(Debug)]
pub struct SessionRequests {
    owner: String,
    session: String,
    rows: Vec<AgentRequestRow>,
    index: RapidHashMap<String, usize>,
}

impl SessionRequests {
    pub fn new(owner: &str, session: &str, rows: Vec<AgentRequestRow>) -> anyhow::Result<Self> {
        let mut index = RapidHashMap::default();
        for (position, row) in rows.iter().enumerate() {
            if row.node_did.as_deref() != Some(owner) || row.session_id.as_deref() != Some(session)
            {
                continue;
            }
            let Some(doc) = row.doc_id.as_deref().filter(|doc| !doc.is_empty()) else {
                continue;
            };
            anyhow::ensure!(
                index.insert(doc.to_owned(), position).is_none(),
                "duplicate physical request document in ancestry observation"
            );
        }
        Ok(Self {
            owner: owner.to_owned(),
            session: session.to_owned(),
            rows,
            index,
        })
    }

    pub async fn load<R>(txn: &R, owner: &str, session: &str) -> anyhow::Result<Self>
    where
        R: ConfigRead,
    {
        Self::new(
            owner,
            session,
            load_session_request_rows(txn, owner, session).await?,
        )
    }

    /// Load only `asked` and their physical ancestor chain
    /// (`retry_parent_request_doc_id` and `caused_by_parent_request_doc_id`),
    /// avoiding a full-session `AgentRequest` scan.
    pub async fn load_for_asked<R>(
        txn: &R,
        owner: &str,
        session: &str,
        asked: &[String],
    ) -> anyhow::Result<Self>
    where
        R: ConfigRead,
    {
        const CHUNK: usize = 64;
        let fields = session_request_fields();
        let escaped_did = escape_graphql_string(owner);
        let escaped_session = escape_graphql_string(session);
        let mut seen = RapidHashSet::default();
        let mut frontier = Vec::new();
        for doc in asked {
            if !doc.is_empty() && seen.insert(doc.clone()) {
                frontier.push(doc.clone());
            }
        }
        let mut rows = Vec::new();
        while !frontier.is_empty() {
            let take = frontier.len().min(CHUNK);
            let batch: Vec<String> = frontier.drain(..take).collect();
            let ids =
                gents_store::graphql::graphql_string_list_literal(batch.iter().map(String::as_str));
            let response = txn
                .execute_read(&format!(
                    r#"{{ AgentRequest(filter: {{ _docID: {{ _in: {ids} }}, node_did: {{ _eq: "{escaped_did}" }}, filed_under: {{ node_did: {{ _eq: "{escaped_did}" }}, session_id: {{ _eq: "{escaped_session}" }} }}, session_id: {{ _eq: "{escaped_session}" }} }}) {{ {fields} }} }}"#
                ))
                .await?;
            let page: Vec<AgentRequestRow> = serde_json::from_value(
                response
                    .pointer("/data/AgentRequest")
                    .cloned()
                    .context("request query omitted rows")?,
            )?;
            for row in page {
                if let Some(parent) = row
                    .retry_parent_request_doc_id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                {
                    if seen.insert(parent.to_owned()) {
                        frontier.push(parent.to_owned());
                    }
                }
                if let Some(parent) = row
                    .caused_by_parent_request_doc_id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                {
                    if seen.insert(parent.to_owned()) {
                        frontier.push(parent.to_owned());
                    }
                }
                rows.push(row);
            }
        }
        Self::new(owner, session, rows)
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn rows(&self) -> &[AgentRequestRow] {
        &self.rows
    }

    /// The indexed row of a physical request, without checks.
    pub fn row(&self, doc: &str) -> Option<&AgentRequestRow> {
        self.index.get(doc).map(|position| &self.rows[*position])
    }

    /// A normal request of this owner/session whose signed receipt verifies.
    pub fn request(&self, doc: &str) -> anyhow::Result<&AgentRequestRow> {
        let row = self
            .row(doc)
            .context("request is absent from its owner/session observation")?;
        anyhow::ensure!(
            row.purpose == Some(gents_protocol::request_admission::RequestPurpose::Normal),
            "assignment request is auxiliary"
        );
        gents_store::identity::request_receipt::verify_request_receipt_signature(row)?;
        Ok(row)
    }
}

/// A plugin's failure to determine one request's key, as the chain of
/// messages of the error it met, outermost first. Core rebuilds the error
/// with the same messages when it consults that request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeFailure {
    pub chain: Vec<String>,
}

impl ScopeFailure {
    pub fn of(error: &anyhow::Error) -> Self {
        Self {
            chain: error.chain().map(ToString::to_string).collect(),
        }
    }

    fn refused(&self, plugin: &'static str) -> ScopeRefused {
        let mut messages = self.chain.iter();
        let message = messages.next().cloned().unwrap_or_default();
        let cause = messages.rev().fold(None, |cause, message| {
            Some(Box::new(ScopeCause {
                message: message.clone(),
                cause,
            }))
        });
        ScopeRefused {
            plugin,
            message,
            cause,
        }
    }
}

/// Lean `Hooks.Refusal.refused` for one request at `request.queue.scope`.
/// It reads as the error the plugin met, message by message, so a caller sees
/// the text it saw before the answer moved behind the seam.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ScopeRefused {
    pub plugin: &'static str,
    message: String,
    #[source]
    cause: Option<Box<ScopeCause>>,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ScopeCause {
    message: String,
    #[source]
    cause: Option<Box<ScopeCause>>,
}

/// Lean `Hooks.QueueScope.Answer` for one request; a request absent from a
/// plugin's answers is unanswered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeAnswer {
    Keyed(RequestAssignmentScope),
    Failed(ScopeFailure),
}

/// One plugin's answers at `request.queue.scope`, by physical request.
pub type ScopeAnswers = RapidHashMap<String, ScopeAnswer>;

/// The queue partition of one request: the keys plugins answered, named by
/// plugin, in the fixed plugin order. Core compares partitions and does not
/// interpret a key, except `referenced` below. Empty is the unscoped default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Partition(Vec<(&'static str, RequestAssignmentScope)>);

impl Partition {
    pub fn keys(&self) -> &[(&'static str, RequestAssignmentScope)] {
        &self.0
    }

    /// The first answered key that names an assignment reference. A wake
    /// enqueued for a request carries it in its signed input, so the wake's
    /// creation stamp names the partition its cause was answered with.
    pub fn referenced(&self) -> Option<&GoalAssignmentInput> {
        self.0.iter().find_map(|(_, key)| match key {
            RequestAssignmentScope::Referenced(reference) => Some(reference),
            RequestAssignmentScope::Unassigned | RequestAssignmentScope::Unresolved { .. } => None,
        })
    }
}

/// Lean `Hooks.QueueScope.partition`: the first failure in plugin order is
/// the request's error; otherwise the answered keys in plugin order.
pub fn partition(named: &[(&'static str, ScopeAnswers)], doc: &str) -> anyhow::Result<Partition> {
    let mut keys = Vec::new();
    for (plugin, answers) in named {
        match answers.get(doc) {
            None => {}
            Some(ScopeAnswer::Keyed(key)) => keys.push((*plugin, key.clone())),
            Some(ScopeAnswer::Failed(failure)) => return Err(failure.refused(plugin).into()),
        }
    }
    Ok(Partition(keys))
}

/// What `request.queue.scope` returns to a queue or claim site: core's request
/// rows for the session and each plugin's answers for the requests asked.
#[derive(Debug)]
pub struct QueueScopes {
    requests: Arc<SessionRequests>,
    asked: RapidHashSet<String>,
    answers: Vec<(&'static str, ScopeAnswers)>,
}

impl QueueScopes {
    pub(crate) fn new(
        requests: Arc<SessionRequests>,
        asked: &[String],
        answers: Vec<(&'static str, ScopeAnswers)>,
    ) -> Self {
        Self {
            requests,
            asked: asked.iter().cloned().collect(),
            answers,
        }
    }

    pub fn request(&self, doc: &str) -> anyhow::Result<&AgentRequestRow> {
        self.requests.request(doc)
    }

    pub fn scope(&self, doc: &str) -> anyhow::Result<Partition> {
        self.requests.request(doc)?;
        anyhow::ensure!(
            self.asked.contains(doc),
            "request {doc} was not asked for its queue partition"
        );
        partition(&self.answers, doc)
    }

    pub fn scope_for_request(&self, doc: &str, request_id: &str) -> anyhow::Result<Partition> {
        anyhow::ensure!(
            self.requests.request(doc)?.request_id == request_id,
            "assignment request logical identity differs from its physical observation"
        );
        self.scope(doc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[nuclei::test]
    async fn load_for_asked_fetches_ancestor_chain_without_unrelated_session_rows() {
        let signed_home = gents_documents::test_support::SignedHome::start(
            "queue-scope-asked",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let agent = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, _user, _owner) = signed_home.into_parts();
        let node_did = db.node_identity.did().to_owned();
        let session_id = "asked-chain-session";
        let agent_did = agent.agent_did.clone();
        let agent_identity =
            gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &agent)
                .unwrap();
        let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
            db.node.clone(),
            ::identity::Did::new(agent_identity.did()).unwrap(),
            agent_identity.as_ref(),
        )
        .unwrap();
        let insert = |request_id: &str, caused_parent: Option<&str>, retry_parent: Option<&str>| {
            json!({
                "request_id": request_id,
                "purpose": "normal",
                "node_did": node_did,
                "agent_did": agent_did,
                "session_id": session_id,
                "caused_by_parent_request_doc_id": caused_parent,
                "retry_parent_request_doc_id": retry_parent,
                "lifecycle_state": "pending",
                "created_at": "2026-10-01T00:00:00Z",
                "retry_count": 0,
                "request_hop": 0
            })
        };
        let (root_doc, child_doc, retry_doc, unrelated_doc) = agent_access
            .transact_write("test.queue_scope_asked.seed", |txn| {
                Box::pin(async move {
                    let create = |input: serde_json::Value| {
                        let literal =
                            gents_protocol::graphql::graphql_input_literal(&input).unwrap();
                        format!("mutation {{ create_AgentRequest(input: {literal}) {{ _docID }} }}")
                    };
                    let r = txn
                        .execute(
                            &gents_store::test_support::filed_rows_in_txn(
                                txn,
                                &create(insert("req-root", None, None)),
                            )
                            .await,
                        )
                        .await?;
                    let root = gents_store::graphql::created_doc_id(&r, "AgentRequest")?;
                    let c = txn
                        .execute(
                            &gents_store::test_support::filed_rows_in_txn(
                                txn,
                                &create(insert("req-child", Some(&root), None)),
                            )
                            .await,
                        )
                        .await?;
                    let child = gents_store::graphql::created_doc_id(&c, "AgentRequest")?;
                    let t = txn
                        .execute(
                            &gents_store::test_support::filed_rows_in_txn(
                                txn,
                                &create(insert("req-retry", None, Some(&child))),
                            )
                            .await,
                        )
                        .await?;
                    let retry = gents_store::graphql::created_doc_id(&t, "AgentRequest")?;
                    let u = txn
                        .execute(
                            &gents_store::test_support::filed_rows_in_txn(
                                txn,
                                &create(insert("req-unrelated", None, None)),
                            )
                            .await,
                        )
                        .await?;
                    let unrelated = gents_store::graphql::created_doc_id(&u, "AgentRequest")?;
                    Ok::<_, anyhow::Error>((root, child, retry, unrelated))
                })
            })
            .await
            .unwrap();

        let loaded = agent_access
            .transact_readonly("test.queue_scope_asked.load", |txn| {
                let node_did = node_did.clone();
                let retry_doc = retry_doc.clone();
                Box::pin(async move {
                    SessionRequests::load_for_asked(
                        txn,
                        &node_did,
                        session_id,
                        &[retry_doc.clone(), retry_doc, String::new()],
                    )
                    .await
                })
            })
            .await
            .unwrap();

        assert_eq!(loaded.rows().len(), 3);
        assert!(loaded.row(&retry_doc).is_some());
        assert!(loaded.row(&child_doc).is_some());
        assert!(loaded.row(&root_doc).is_some());
        assert!(loaded.row(&unrelated_doc).is_none());

        db.node.shutdown().await.unwrap();
    }
}
