use anyhow::{bail, Result};
use gents_store::config_client::ConfigRead;

use super::investigation::{
    build_session_investigation, session_investigation_calls_scoped_query,
    session_investigation_scoped_query,
};
use super::{
    clean, decode, InvestigationCallsEnvelope, InvestigationEnvelope, SessionInvestigationSnapshot,
};

pub async fn load_session_investigation(
    access: &dyn ConfigRead,
    node_did: &str,
    session_id: &str,
) -> Result<SessionInvestigationSnapshot> {
    let node_did = node_did.trim();
    let session_id = session_id.trim();
    if node_did.is_empty() || session_id.is_empty() {
        bail!("sessions get requires a running node DID and non-empty session_id");
    }

    let response = access
        .execute_read(&session_investigation_scoped_query(
            node_did, session_id, None,
        ))
        .await?;
    let envelope: InvestigationEnvelope = decode(response.get("data"), "session investigation")?;
    if envelope.requests.is_empty() {
        bail!("session '{session_id}' has no requests owned by this agent");
    }

    let request_doc_ids = envelope
        .requests
        .iter()
        .filter_map(|request| clean(request.doc_id.as_ref()))
        .collect::<Vec<_>>();
    if request_doc_ids.len() != envelope.requests.len() {
        bail!("session investigation contains a request without a physical document ID");
    }
    let response = access
        .execute_read(&session_investigation_calls_scoped_query(
            node_did,
            session_id,
            &request_doc_ids,
            None,
        ))
        .await?;
    let calls: InvestigationCallsEnvelope =
        decode(response.get("data"), "session investigation calls")?;

    let mut audit_usage = Vec::with_capacity(envelope.requests.len());
    for request in &envelope.requests {
        let observation =
            match gents_session::usage::title_audit_usage::load_parent_inclusive_audit_usage(
                access, request,
            )
            .await
            {
                Ok(usage) => gents_session::usage::title_audit_usage::ParentAuditUsageObservation::Available { usage },
                Err(error) => gents_session::usage::title_audit_usage::ParentAuditUsageObservation::Unavailable {
                    parent_request_doc_id: request.doc_id.clone(),
                    parent_request_id: request.request_id.clone(),
                    error: gents_protocol::error_chain::ErrorChain(&error).to_string(),
                },
            };
        audit_usage.push(observation);
    }
    let mut snapshot = build_session_investigation(node_did, session_id, envelope, calls)?;
    snapshot.parent_inclusive_audit_usage = audit_usage;
    Ok(snapshot)
}
