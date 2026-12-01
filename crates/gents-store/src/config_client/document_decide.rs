use serde::Deserialize;
use serde_json::json;

use super::{ConfigClientError, GraphqlEndpoint};

#[derive(Debug, Clone, Copy)]
pub struct DocumentAccessQuestion<'a> {
    pub actor: &'a str,
    pub permission: &'a str,
    pub policy_id: &'a str,
    pub resource_name: &'a str,
    pub doc_id: &'a str,
}

#[derive(Debug, thiserror::Error)]
pub enum DocumentDecideError {
    #[error("{0}")]
    Authorize(#[source] ConfigClientError),
    #[error("requesting DefraDB ACP decision: {0}")]
    Request(#[source] reqwest::Error),
    #[error("reading DefraDB ACP decision response: {0}")]
    ReadBody(#[source] reqwest::Error),
    #[error("DefraDB decision endpoint returned {status}: {body}")]
    Refused {
        status: reqwest::StatusCode,
        body: String,
    },
    #[error("decoding DefraDB ACP decision: {0}")]
    Decode(#[source] serde_json::Error),
}

#[derive(Debug, Deserialize)]
struct DecisionResponse {
    allowed: bool,
}

/// Ask DefraDB's `POST {api_base}/acp/document/decide` whether `question.actor`
/// holds `question.permission` on the document. `authorization` is applied
/// to the request when present; callers own the client and its timeout.
pub async fn decide_document_access(
    client: &reqwest::Client,
    api_base: &str,
    authorization: Option<&GraphqlEndpoint>,
    question: &DocumentAccessQuestion<'_>,
) -> Result<bool, DocumentDecideError> {
    let timer = crate::acp_telemetry::AcpOpTimer::start("check_doc_access");
    let result = decide_document_access_inner(client, api_base, authorization, question).await;
    if timer.is_active() {
        let backend = authorization.map_or(
            crate::acp_telemetry::AcpBackend::Local,
            crate::acp_telemetry::AcpBackend::of_endpoint,
        );
        timer.finish(
            backend,
            question.resource_name,
            question.permission,
            result.is_ok(),
        );
    }
    result
}

async fn decide_document_access_inner(
    client: &reqwest::Client,
    api_base: &str,
    authorization: Option<&GraphqlEndpoint>,
    question: &DocumentAccessQuestion<'_>,
) -> Result<bool, DocumentDecideError> {
    let url = format!("{}/acp/document/decide", api_base.trim_end_matches('/'));
    let body = json!({
        "actor": question.actor,
        "permission": question.permission,
        "policyID": question.policy_id,
        "resourceName": question.resource_name,
        "docID": question.doc_id,
    });
    let response = match authorization {
        Some(endpoint) => endpoint
            .send_resolving(|endpoint| endpoint.authorize(client.post(&url).json(&body)))
            .await
            .map_err(DocumentDecideError::Authorize)?,
        None => client.post(&url).json(&body).send().await,
    }
    .map_err(DocumentDecideError::Request)?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(DocumentDecideError::ReadBody)?;
    if !status.is_success() {
        return Err(DocumentDecideError::Refused { status, body });
    }
    let decision: DecisionResponse =
        serde_json::from_str(&body).map_err(DocumentDecideError::Decode)?;
    Ok(decision.allowed)
}
