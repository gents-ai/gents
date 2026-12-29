use super::*;
use chrono::Utc;
use gents_protocol::document_query::fields::session_access_grant as grant_fields;
use gents_protocol::operations::session::SessionRef;
use gents_store::config_client::{ConfigApplyTxn, TransactionFailure};
use gents_store::graphql::{created_doc_id, escape_graphql_string, single_mutation_document};
use serde_json::json;

async fn load_session_in_txn(
    txn: &ConfigApplyTxn<'_>,
    doc_id: &str,
    reference: &SessionRef,
) -> Result<gents_protocol::session::SessionOwnerRow> {
    let owner =
        gents_store::config_client::agent_session::load_agent_session_by_doc_id_in_txn(txn, doc_id)
            .await?
            .context("session access target was not found")?;
    let matches_requester = reference
        .requester_did
        .as_deref()
        .is_none_or(|requester| owner.session.requester_did.as_deref() == Some(requester));
    anyhow::ensure!(
        owner.doc_id == doc_id
            && owner.session.node_did == reference.node_did
            && owner.session.session_id == reference.session_id
            && matches_requester,
        "session access target scope did not match the requested session"
    );
    Ok(owner)
}

async fn grants_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    subject_did: Option<&str>,
    role: Option<SessionAccessRole>,
) -> Result<Vec<GrantRow>> {
    let mut filter = Filter::eq(grant_fields::FILED_UNDER_ID, session_doc_id);
    if let Some(subject) = subject_did {
        filter = filter.and(Filter::eq(grant_fields::SUBJECT_DID, subject));
    }
    if let Some(role) = role {
        filter = filter.and(Filter::eq(grant_fields::ROLE, role.as_str()));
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
) -> Result<SessionAccessReceipt> {
    let owner = load_session_in_txn(txn, session_doc_id, reference).await?;
    let subject = identity::Did::new(subject_did)?;
    let actor = txn
        .actor_did()
        .context("session access grant requires an authenticated actor")?
        .to_owned();
    let existing = grants_in_txn(txn, &owner.doc_id, Some(subject_did), Some(role)).await?;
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
        let input = json!({
            "_filed_underID": owner.doc_id,
            "session_doc_id": owner.doc_id,
            "node_did": owner.session.node_did,
            "session_id": owner.session.session_id,
            "agent_did": owner.session.agent_did,
            "subject_did": subject_did,
            "role": role.as_str(),
            "granted_by_did": actor,
            "granted_at": now,
        });
        let created = txn
            .execute_client_signed_create(
                "mutation($input: SessionAccessGrantMutationInputArg!) { create_SessionAccessGrant(input: $input) { _docID } }",
                &json!({"input": input}),
                gents_protocol::schemas::SESSION_ACCESS_GRANT,
            )
            .await?;
        let doc_id = created_doc_id(&created, COLLECTION)?;
        txn.add_actor_relationship(COLLECTION, &doc_id, "reader", &subject)
            .await?;
        let agent = identity::Did::new(&owner.session.agent_did)?;
        txn.add_actor_relationship(COLLECTION, &doc_id, "reader", &agent)
            .await?;
        SessionAccessGrantView {
            doc_id,
            session_doc_id: owner.doc_id.clone(),
            node_did: owner.session.node_did.clone(),
            session_id: owner.session.session_id.clone(),
            agent_did: owner.session.agent_did.clone(),
            subject_did: subject_did.to_owned(),
            role,
            granted_by_did: actor,
            granted_at: now,
            revoked_at: None,
            revoked_by_did: None,
        }
    };
    txn.add_actor_relationship("AgentSession", &owner.doc_id, role.as_str(), &subject)
        .await?;
    crate::session::touch_session_in_txn(txn, &owner, &Utc::now().to_rfc3339()).await?;

    let (keeps_read, keeps_reply) =
        session_access_state_in_txn(txn, &owner.doc_id, &subject).await?;
    Ok(SessionAccessReceipt {
        grant,
        keeps_read,
        keeps_reply,
    })
}

async fn session_access_state_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_doc_id: &str,
    subject: &identity::Did,
) -> Result<(bool, bool)> {
    let doc_ids = [session_doc_id.to_owned()];
    let reply = txn
        .actor_holds_document_permission(
            subject,
            "AgentSession",
            &doc_ids,
            defra_node::DocumentAccessMode::Named {
                permission: "reply".into(),
                node_permission: acp::nac::NodePermission::DocumentRead,
            },
        )
        .await?;
    let read = reply
        || txn
            .actor_holds_document_permission(
                subject,
                "AgentSession",
                &doc_ids,
                defra_node::DocumentAccessMode::Named {
                    permission: "read".into(),
                    node_permission: acp::nac::NodePermission::DocumentRead,
                },
            )
            .await?;
    Ok((read, reply))
}

pub async fn grant_local(
    access: &ConfigAccess,
    input: &SessionAccessInput,
) -> Result<SessionAccessReceipt, SessionOperationError> {
    let subject_did = input.subject_did.trim();
    if subject_did.is_empty() {
        return Err(SessionOperationError::FieldRequired("subject_did"));
    }
    identity::Did::new(subject_did).map_err(|_| SessionOperationError::InvalidDid {
        field: "subject_did",
        value: subject_did.to_owned(),
    })?;
    let session_doc_id = session_doc_id(access, &input.session).await?;
    let reference = input.session.clone();
    let subject_did = subject_did.to_owned();
    let role = input.role;
    local_actor(access)?;
    access
        .transact_embedded_client("session.access.grant", |txn| {
            let reference = &reference;
            let subject_did = &subject_did;
            let session_doc_id = &session_doc_id;
            Box::pin(async move {
                grant_in_txn(txn, session_doc_id, reference, subject_did, role)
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
    let subject =
        identity::Did::new(subject_did).map_err(|_| SessionOperationError::InvalidDid {
            field: "subject_did",
            value: subject_did.to_owned(),
        })?;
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
                let owner = load_session_in_txn(txn, session_doc_id, reference).await?;
                let actor = txn
                    .actor_did()
                    .context("session access revocation requires an authenticated actor")?
                    .to_owned();
                txn.delete_session_grant(&owner.doc_id, role, subject)
                    .await?;

                let now = Utc::now().to_rfc3339();
                for row in grants_in_txn(txn, &owner.doc_id, Some(subject_did), Some(role)).await? {
                    if row.revoked_at.is_none() {
                        set_grant_revoked_in_txn(txn, &row.doc_id, Some(&actor), Some(&now))
                            .await?;
                    }
                }
                crate::session::touch_session_in_txn(txn, &owner, &now).await?;
                let (kept_read, kept_reply) =
                    session_access_state_in_txn(txn, &owner.doc_id, subject).await?;
                Ok::<_, ApplyError>(SessionAccessRevokeReceipt {
                    session_doc_id: owner.doc_id,
                    node_did: owner.session.node_did,
                    session_id: owner.session.session_id,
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
