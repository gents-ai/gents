use super::*;
use chrono::Utc;
use gents_protocol::document_query::fields::agent_session as session_fields;
use gents_protocol::operations::session::SessionRef;
use gents_store::config_client::{ConfigApplyTxn, TransactionFailure};
use gents_store::graphql::{created_doc_id, escape_graphql_string, single_mutation_document};
use serde_json::json;
#[derive(Debug, Clone)]
struct SessionTarget {
    doc_id: String,
    node_did: String,
    session_id: String,
    agent_did: String,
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
        txn.add_resource_relationship(COLLECTION, &doc_id, "session", "sessions", &session.doc_id)
            .await?;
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
