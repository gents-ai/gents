use anyhow::{Context, Result};
use chrono::Utc;
use gents_protocol::document_query::{
    fields::{agent_session as session_fields, session_access_grant as fields},
    Filter, Query, Selection,
};
use gents_protocol::operations::session::{
    SessionAccessGrantView, SessionAccessInput, SessionAccessListInput, SessionAccessReceipt,
    SessionAccessRevokeReceipt, SessionAccessRole, SessionOperationError, SessionRef,
};
use gents_store::config_client::{
    ConfigAccess, ConfigApplyTxn, ConfigClientError, TransactionFailure,
};
use gents_store::graphql::{
    created_doc_id, escape_graphql_string, required_rows, single_mutation_document,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::session::session_doc_id;

const COLLECTION: &str = gents_protocol::schemas::SESSION_ACCESS_GRANT_NAME;
const MAILBOX_COLLECTION: &str = gents_protocol::schemas::MAILBOX_ITEM_NAME;
const RUNTIME_RESPONSE_LIMIT: usize = 64 * 1024;

fn passthrough<E>(error: E) -> SessionOperationError
where
    E: Into<anyhow::Error>,
{
    SessionOperationError::Passthrough(gents_protocol::error_chain::PassedThrough::new(Into::<
        anyhow::Error,
    >::into(
        error
    )))
}

#[derive(Debug, Clone)]
struct SessionTarget {
    doc_id: String,
    node_did: String,
    session_id: String,
    agent_did: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GrantRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    session_doc_id: String,
    node_did: String,
    session_id: String,
    agent_did: String,
    subject_did: String,
    role: String,
    granted_by_did: String,
    granted_at: String,
    #[serde(default)]
    revoked_at: Option<String>,
    #[serde(default)]
    revoked_by_did: Option<String>,
}

impl TryFrom<GrantRow> for SessionAccessGrantView {
    type Error = anyhow::Error;

    fn try_from(row: GrantRow) -> Result<Self> {
        let role = SessionAccessRole::parse(&row.role)
            .with_context(|| format!("unknown session access role {}", row.role))?;
        Ok(Self {
            doc_id: row.doc_id,
            session_doc_id: row.session_doc_id,
            node_did: row.node_did,
            session_id: row.session_id,
            agent_did: row.agent_did,
            subject_did: row.subject_did,
            role,
            granted_by_did: row.granted_by_did,
            granted_at: row.granted_at,
            revoked_at: row.revoked_at,
            revoked_by_did: row.revoked_by_did,
        })
    }
}

fn grant_selection() -> Selection<fields::Doc> {
    Selection::doc_id()
        .field(fields::SESSION_DOC_ID)
        .field(fields::NODE_DID)
        .field(fields::SESSION_ID)
        .field(fields::AGENT_DID)
        .field(fields::SUBJECT_DID)
        .field(fields::ROLE)
        .field(fields::GRANTED_BY_DID)
        .field(fields::GRANTED_AT)
        .field(fields::REVOKED_AT)
        .field(fields::REVOKED_BY_DID)
}

fn decode_grants(response: &Value) -> Result<Vec<GrantRow>> {
    let response: query::QueryResponse = serde_json::from_value(response.clone())?;
    required_rows(&response, COLLECTION)?
        .into_iter()
        .map(|row| serde_json::from_value(row).map_err(anyhow::Error::from))
        .collect()
}

async fn load_session_in_txn(
    txn: &ConfigApplyTxn<'_>,
    doc_id: &str,
    reference: &SessionRef,
) -> Result<SessionTarget> {
    let mut filter = Filter::eq(session_fields::DOC_ID, doc_id)
        .and(Filter::eq(session_fields::NODE_DID, &reference.node_did))
        .and(Filter::eq(
            session_fields::SESSION_ID,
            &reference.session_id,
        ));
    if let Some(requester) = reference.requester_did.as_deref() {
        filter = filter.and(Filter::eq(session_fields::REQUESTER_DID, requester));
    }
    let rendered = Query::select(
        Selection::doc_id()
            .field(session_fields::NODE_DID)
            .field(session_fields::SESSION_ID)
            .field(session_fields::AGENT_DID),
    )
    .filter(filter)
    .limit(2)
    .render();
    let response = txn.run(&rendered).await?;
    let response: query::QueryResponse = serde_json::from_value(response)?;
    let rows = required_rows::<Value>(&response, "AgentSession")?;
    let [row] = rows.as_slice() else {
        anyhow::bail!("session access target was not found or was ambiguous");
    };
    let owner = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn,
        &reference.node_did,
        &reference.session_id,
    )
    .await?
    .context("session access target disappeared")?;
    crate::session::touch_session_in_txn(txn, &owner, &Utc::now().to_rfc3339()).await?;
    Ok(SessionTarget {
        doc_id: row["_docID"]
            .as_str()
            .context("AgentSession omitted its document ID")?
            .to_owned(),
        node_did: row["node_did"]
            .as_str()
            .context("AgentSession omitted node_did")?
            .to_owned(),
        session_id: row["session_id"]
            .as_str()
            .context("AgentSession omitted session_id")?
            .to_owned(),
        agent_did: row["agent_did"]
            .as_str()
            .context("AgentSession omitted agent_did")?
            .to_owned(),
    })
}

async fn node_doc_in_txn(txn: &ConfigApplyTxn<'_>, node_did: &str) -> Result<String> {
    let (doc_id, _) = gents_documents::read_desired_state_record_in_txn(
        txn,
        gents_store::collection::Collection::Node,
        node_did,
        node_did,
    )
    .await?
    .with_context(|| format!("node {node_did} is unavailable"))?;
    Ok(doc_id)
}

async fn grants_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    subject_did: Option<&str>,
    role: Option<SessionAccessRole>,
) -> Result<Vec<GrantRow>> {
    let mut filter = Filter::eq(fields::SESSION_DOC_ID, session_doc_id);
    if let Some(subject) = subject_did {
        filter = filter.and(Filter::eq(fields::SUBJECT_DID, subject));
    }
    if let Some(role) = role {
        filter = filter.and(Filter::eq(fields::ROLE, role.as_str()));
    }
    let rendered = Query::select(grant_selection()).filter(filter).render();
    decode_grants(&txn.run(&rendered).await?)
}

async fn set_grant_revoked_in_txn(
    txn: &ConfigApplyTxn<'_>,
    doc_id: &str,
    revoked_by: Option<&str>,
    revoked_at: Option<&str>,
) -> Result<()> {
    let mutation = format!(
        "mutation($input: SessionAccessGrantMutationInputArg!) {{ update_SessionAccessGrant(docID: \"{}\", input: $input) {{ _docID }} }}",
        escape_graphql_string(doc_id)
    );
    let response = txn
        .execute_client_signed_update(
            &mutation,
            &json!({"input": {"revoked_at": revoked_at, "revoked_by_did": revoked_by}}),
            gents_protocol::schemas::SESSION_ACCESS_GRANT,
        )
        .await?;
    let response = query::QueryResponse::success(response.get("data").cloned().unwrap_or_default());
    let updated = single_mutation_document(&response, "update_SessionAccessGrant")?;
    anyhow::ensure!(
        updated.is_some(),
        "session access grant revocation was not recorded"
    );
    Ok(())
}

async fn grant_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    reference: &SessionRef,
    subject_did: &str,
    role: SessionAccessRole,
    publisher_node: Option<&str>,
) -> Result<SessionAccessReceipt> {
    let session = load_session_in_txn(txn, session_doc_id, reference).await?;
    let subject = identity::Did::new(subject_did)?;
    let actor = txn
        .actor_did()
        .context("session access grant requires an authenticated actor")?
        .to_owned();
    let existing = grants_in_txn(txn, &session.doc_id, Some(subject_did), Some(role)).await?;
    let grant = if let Some(row) = existing.into_iter().next() {
        if row.revoked_at.is_some() {
            set_grant_revoked_in_txn(txn, &row.doc_id, None, None).await?;
        }
        SessionAccessGrantView::try_from(GrantRow {
            revoked_at: None,
            revoked_by_did: None,
            ..row
        })?
    } else {
        let now = Utc::now().to_rfc3339();
        let mut input = json!({
            "session_doc_id": session.doc_id,
            "node_did": session.node_did,
            "session_id": session.session_id,
            "agent_did": session.agent_did,
            "subject_did": subject_did,
            "role": role.as_str(),
            "granted_by_did": actor,
            "granted_at": now,
            "initial_reader_did": subject_did,
        });
        if let Some(parent) = publisher_node {
            input[gents_protocol::schemas::PUBLISHER_NODE_ID_FIELD] = json!(parent);
        }
        let created = txn
            .execute_client_signed_create(
                "mutation($input: SessionAccessGrantMutationInputArg!) { create_SessionAccessGrant(input: $input) { _docID } }",
                &json!({"input": input}),
                gents_protocol::schemas::SESSION_ACCESS_GRANT,
            )
            .await?;
        let doc_id = created_doc_id(&created, COLLECTION)?;
        if publisher_node.is_none() {
            let node_doc = node_doc_in_txn(txn, &session.node_did).await?;
            txn.add_resource_relationship(COLLECTION, &doc_id, "parent", "nodes", &node_doc)
                .await?;
        }
        SessionAccessGrantView {
            doc_id,
            session_doc_id: session.doc_id.clone(),
            node_did: session.node_did.clone(),
            session_id: session.session_id.clone(),
            agent_did: session.agent_did.clone(),
            subject_did: subject_did.to_owned(),
            role,
            granted_by_did: actor,
            granted_at: now,
            revoked_at: None,
            revoked_by_did: None,
        }
    };
    txn.add_actor_relationship(COLLECTION, &grant.doc_id, "reader", &subject)
        .await?;
    let agent = identity::Did::new(&session.agent_did)?;
    txn.add_actor_relationship(COLLECTION, &grant.doc_id, "reader", &agent)
        .await?;
    txn.add_actor_relationship("AgentSession", &session.doc_id, role.as_str(), &subject)
        .await?;
    if role == SessionAccessRole::Replier {
        set_session_mailbox_responders_in_txn(txn, &session, &subject, true).await?;
    }
    let active = grants_in_txn(txn, &session.doc_id, Some(subject_did), None).await?;
    let keeps_reply = active
        .iter()
        .any(|row| row.revoked_at.is_none() && row.role == SessionAccessRole::Replier.as_str());
    let keeps_read = keeps_reply
        || active
            .iter()
            .any(|row| row.revoked_at.is_none() && row.role == SessionAccessRole::Reader.as_str());
    Ok(SessionAccessReceipt {
        grant,
        keeps_read,
        keeps_reply,
    })
}

pub async fn grant(
    access: &ConfigAccess,
    input: &SessionAccessInput,
) -> Result<SessionAccessReceipt, SessionOperationError> {
    match access.runtime_write_endpoint() {
        Some(endpoint) => gents_store::config_client::post_runtime_json(
            endpoint,
            gents_protocol::operations::session::SESSION_ACCESS_GRANT_PATH,
            input,
            RUNTIME_RESPONSE_LIMIT,
        )
        .await
        .map_err(passthrough),
        None => grant_local(access, input).await,
    }
}

pub async fn grant_local(
    access: &ConfigAccess,
    input: &SessionAccessInput,
) -> Result<SessionAccessReceipt, SessionOperationError> {
    let subject_did = input.subject_did.trim();
    if subject_did.is_empty() {
        return Err(SessionOperationError::FieldRequired("subject_did"));
    }
    identity::Did::new(subject_did).map_err(passthrough)?;
    let session_doc_id = session_doc_id(access, &input.session).await?;
    let publisher_node = access
        .transport_publisher_node()
        .await
        .map_err(passthrough)?;
    let reference = input.session.clone();
    let subject_did = subject_did.to_owned();
    let role = input.role;
    local_actor(access)?;
    access
        .transact_embedded_client("session.access.grant", |txn| {
            let reference = &reference;
            let subject_did = &subject_did;
            let session_doc_id = &session_doc_id;
            let publisher_node = publisher_node.as_deref();
            Box::pin(async move {
                grant_in_txn(
                    txn,
                    session_doc_id,
                    reference,
                    subject_did,
                    role,
                    publisher_node,
                )
                .await
                .map_err(ApplyError::Other)
            })
        })
        .await
        .map_err(SessionOperationError::from)
}

pub async fn revoke(
    access: &ConfigAccess,
    input: &SessionAccessInput,
) -> Result<SessionAccessRevokeReceipt, SessionOperationError> {
    match access.runtime_write_endpoint() {
        Some(endpoint) => gents_store::config_client::post_runtime_json(
            endpoint,
            gents_protocol::operations::session::SESSION_ACCESS_REVOKE_PATH,
            input,
            RUNTIME_RESPONSE_LIMIT,
        )
        .await
        .map_err(passthrough),
        None => revoke_local(access, input).await,
    }
}

pub async fn revoke_local(
    access: &ConfigAccess,
    input: &SessionAccessInput,
) -> Result<SessionAccessRevokeReceipt, SessionOperationError> {
    let subject_did = input.subject_did.trim();
    if subject_did.is_empty() {
        return Err(SessionOperationError::FieldRequired("subject_did"));
    }
    let subject = identity::Did::new(subject_did).map_err(passthrough)?;
    let session_doc_id = session_doc_id(access, &input.session).await?;
    let reference = input.session.clone();
    let subject_did = subject_did.to_owned();
    let role = input.role;
    local_actor(access)?;
    access
        .transact_embedded_client("session.access.revoke", |txn| {
            let reference = &reference;
            let subject = &subject;
            let subject_did = &subject_did;
            let session_doc_id = &session_doc_id;
            Box::pin(async move {
                let session = load_session_in_txn(txn, session_doc_id, reference).await?;
                let actor = txn
                    .actor_did()
                    .context("session access revocation requires an authenticated actor")?
                    .to_owned();
                txn.delete_session_grant(&session.doc_id, role, subject)
                    .await?;
                if role == SessionAccessRole::Replier {
                    set_session_mailbox_responders_in_txn(txn, &session, subject, false).await?;
                }
                let now = Utc::now().to_rfc3339();
                for row in
                    grants_in_txn(txn, &session.doc_id, Some(subject_did), Some(role)).await?
                {
                    if row.revoked_at.is_none() {
                        set_grant_revoked_in_txn(txn, &row.doc_id, Some(&actor), Some(&now))
                            .await?;
                    }
                }
                let active = grants_in_txn(txn, &session.doc_id, Some(subject_did), None).await?;
                let kept_reply = active.iter().any(|row| {
                    row.revoked_at.is_none() && row.role == SessionAccessRole::Replier.as_str()
                });
                let kept_read = kept_reply
                    || active.iter().any(|row| {
                        row.revoked_at.is_none() && row.role == SessionAccessRole::Reader.as_str()
                    });
                Ok::<_, ApplyError>(SessionAccessRevokeReceipt {
                    session_doc_id: session.doc_id,
                    node_did: session.node_did,
                    session_id: session.session_id,
                    subject_did: subject_did.to_owned(),
                    role,
                    kept_read,
                    kept_reply,
                })
            })
        })
        .await
        .map_err(SessionOperationError::from)
}

#[cfg(feature = "embedded-node")]
fn local_actor(access: &ConfigAccess) -> Result<identity::Did, SessionOperationError> {
    access
        .local_node()
        .ok_or(SessionOperationError::IdentityRequired)?;
    let actor = access
        .actor_did()
        .context("session access requires an authenticated actor")
        .map_err(passthrough)?;
    identity::Did::new(&actor).map_err(passthrough)
}

async fn set_session_mailbox_responders_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session: &SessionTarget,
    subject: &identity::Did,
    add: bool,
) -> Result<()> {
    use gents_protocol::document_query::{
        fields::mailbox_item as mailbox_fields, Filter, Query, Selection,
    };
    let rendered = Query::select(Selection::doc_id())
        .filter(Filter::eq(
            mailbox_fields::TARGET_NODE_DID,
            &session.node_did,
        ))
        .filter(Filter::eq(mailbox_fields::SESSION_ID, &session.session_id))
        .filter(Filter::eq(
            mailbox_fields::ANSWER_SCOPE,
            crate::session::mailbox::MailboxAnswerScope::SessionRepliers.as_str(),
        ))
        .render();
    let response: query::QueryResponse = serde_json::from_value(txn.run(&rendered).await?)?;
    let items = required_rows::<Value>(&response, MAILBOX_COLLECTION)?;
    for item in items {
        let doc_id = item["_docID"]
            .as_str()
            .context("MailboxItem omitted its document ID")?;
        if add {
            txn.add_actor_relationship(MAILBOX_COLLECTION, doc_id, "responder", subject)
                .await?;
        } else {
            txn.delete_actor_relationship(MAILBOX_COLLECTION, doc_id, "responder", subject)
                .await?;
        }
    }
    Ok(())
}

pub async fn list(
    access: &ConfigAccess,
    input: &SessionAccessListInput,
) -> Result<Vec<SessionAccessGrantView>, SessionOperationError> {
    let session_doc_id = match input.session.as_ref() {
        Some(reference) => Some(session_doc_id(access, reference).await?),
        None => None,
    };
    let mut query = Query::select(grant_selection());
    if let Some(doc_id) = session_doc_id.as_deref() {
        query = query.filter(Filter::eq(fields::SESSION_DOC_ID, doc_id));
    }
    let response = access.read(&query.render()).await.map_err(passthrough)?;
    let mut grants = decode_grants(&response)
        .map_err(passthrough)?
        .into_iter()
        .filter(|row| input.include_revoked || row.revoked_at.is_none())
        .map(SessionAccessGrantView::try_from)
        .collect::<Result<Vec<_>>>()
        .map_err(passthrough)?;
    grants.sort_by(|left, right| {
        left.granted_at
            .cmp(&right.granted_at)
            .then_with(|| left.doc_id.cmp(&right.doc_id))
    });
    Ok(grants)
}

enum ApplyError {
    Operation(SessionOperationError),
    Other(anyhow::Error),
}

impl From<SessionOperationError> for ApplyError {
    fn from(error: SessionOperationError) -> Self {
        Self::Operation(error)
    }
}

impl From<anyhow::Error> for ApplyError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

impl From<ConfigClientError> for ApplyError {
    fn from(error: ConfigClientError) -> Self {
        Self::Other(error.into())
    }
}

impl From<gents_store::graphql::GraphqlResponseError> for ApplyError {
    fn from(error: gents_store::graphql::GraphqlResponseError) -> Self {
        Self::Other(error.into())
    }
}

impl From<serde_json::Error> for ApplyError {
    fn from(error: serde_json::Error) -> Self {
        Self::Other(error.into())
    }
}

impl From<ApplyError> for SessionOperationError {
    fn from(error: ApplyError) -> Self {
        match error {
            ApplyError::Operation(error) => error,
            ApplyError::Other(error) => passthrough(error),
        }
    }
}

impl TransactionFailure for ApplyError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Operation(_) => None,
            Self::Other(error) => error.config_client_error(),
        }
    }
}

#[cfg(test)]
mod tests;
