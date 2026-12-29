use anyhow::{Context, Result};

use gents_protocol::document_query::{
    fields::session_access_grant as fields, Filter, Query, Selection,
};
use gents_protocol::operations::session::{
    SessionAccessGrantView, SessionAccessInput, SessionAccessListInput, SessionAccessReceipt,
    SessionAccessRevokeReceipt, SessionAccessRole, SessionOperationError,
};
use gents_store::config_client::{ConfigAccess, ConfigClientError};
use gents_store::graphql::required_rows;
use serde::Deserialize;
use serde_json::Value;

use super::session::session_doc_id;

const COLLECTION: &str = gents_protocol::schemas::SESSION_ACCESS_GRANT_NAME;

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
        #[cfg(not(feature = "embedded-node"))]
        None => Err(passthrough(ConfigClientError::EmbeddedAccessRequired)),
        #[cfg(feature = "embedded-node")]
        None => grant_local(access, input).await,
    }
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
        #[cfg(not(feature = "embedded-node"))]
        None => Err(passthrough(ConfigClientError::EmbeddedAccessRequired)),
        #[cfg(feature = "embedded-node")]
        None => revoke_local(access, input).await,
    }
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
        query = query.filter(Filter::eq(fields::FILED_UNDER_ID, doc_id));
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

#[cfg(feature = "embedded-node")]
mod local;
#[cfg(feature = "embedded-node")]
pub use local::{grant_local, revoke_local};
#[cfg(all(test, feature = "embedded-node"))]
mod tests;
