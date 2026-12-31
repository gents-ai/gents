use base64::{engine::general_purpose::STANDARD, Engine as _};
use gents_protocol::output::TerminalOutput;
use gents_protocol::request_admission::{
    AgentRequestAdmissionKind, AgentRequestAdmissionRecord, AgentRequestSigningFields,
    RequestPurpose, RuntimeInternalSourceKind,
};
use gents_protocol::request_input::RequestInput;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use rapidhash::RapidHashMap;
use serde_json::{Map, Value};

use super::DerivedAgentEntry;
use crate::identity::{verify_did_signature, NodeIdentity};
use crate::local::store_migration::{Result, StoreMigrationError};

const RETRY_BUDGET_DOMAIN: &str = "gents/request-retry-budget/v1";

fn retry_budget_payload(node_did: &str, request_doc_id: &str, max_retries: i64) -> Vec<u8> {
    format!("{RETRY_BUDGET_DOMAIN}\n{node_did}\n{request_doc_id}\n{max_retries}").into_bytes()
}

pub(super) async fn resign_retry_budget(
    create_input: &mut Map<String, Value>,
    old_fields: &Map<String, Value>,
    node_identity: &dyn NodeIdentity,
) -> Result<()> {
    let Some(node_did) = create_input.get("node_did").and_then(Value::as_str) else {
        return Ok(());
    };
    let Some(new_req_id) = create_input
        .get("request_doc_id")
        .or_else(|| create_input.get("_requestID"))
        .and_then(Value::as_str)
    else {
        return Ok(());
    };
    let Some(max_retries) = create_input.get("max_retries").and_then(Value::as_i64) else {
        return Ok(());
    };
    let old_req_id = old_fields
        .get("request_doc_id")
        .or_else(|| old_fields.get("_requestID"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if node_did != node_identity.did() {
        return Ok(());
    }
    let old_sig = old_fields
        .get("signature")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !old_sig.is_empty() {
        let verified = STANDARD.decode(old_sig).is_ok_and(|sig| {
            verify_did_signature(
                node_did,
                &retry_budget_payload(node_did, old_req_id, max_retries),
                &sig,
            )
            .unwrap_or(false)
        });
        if !verified {
            return Err(StoreMigrationError::Replay(format!(
                "AgentRequestRetryBudget for {old_req_id} failed source Node signature verification"
            )));
        }
    }
    let sig = node_identity
        .sign(&retry_budget_payload(node_did, new_req_id, max_retries))
        .await
        .map_err(|error| {
            StoreMigrationError::Replay(format!("re-signing AgentRequestRetryBudget: {error}"))
        })?;
    create_input.insert("signature".to_owned(), Value::String(STANDARD.encode(sig)));
    Ok(())
}

pub(super) async fn handle_request_admission_signature(
    create_input: &mut Map<String, Value>,
    old_fields: &Map<String, Value>,
    node_identity: &dyn NodeIdentity,
    derived_agents: &RapidHashMap<String, DerivedAgentEntry>,
) -> Result<()> {
    let Some(kind_str) = create_input.get("admission_kind").and_then(Value::as_str) else {
        return Ok(());
    };
    let Some(signer_did) = create_input
        .get("admission_signer_did")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(());
    };
    let Some(kind) = parse_admission_kind(kind_str) else {
        return Ok(());
    };
    let changed = signed_doc_id_changed(create_input, old_fields);
    if !changed {
        return Ok(());
    }
    if let Some(payload) = build_request_signing_payload(create_input, kind, &signer_did) {
        if signer_did == node_identity.did() {
            let sig = node_identity.sign(&payload).await.map_err(|error| {
                StoreMigrationError::Replay(format!(
                    "re-signing Node AgentRequest admission_signature: {error}"
                ))
            })?;
            create_input.insert(
                "admission_signature".to_owned(),
                Value::String(AgentRequestAdmissionRecord::encode_signature(&sig)),
            );
            return Ok(());
        }
        if let Some(agent) = derived_agents.get(&signer_did) {
            let sig = agent.identity.sign(&payload).await.map_err(|error| {
                StoreMigrationError::Replay(format!(
                    "re-signing Agent AgentRequest admission_signature: {error}"
                ))
            })?;
            create_input.insert(
                "admission_signature".to_owned(),
                Value::String(AgentRequestAdmissionRecord::encode_signature(&sig)),
            );
            return Ok(());
        }
    }
    // Non-terminal Client-signed requests whose signed doc IDs changed cannot
    // pass claim verification without the client's private key; terminalize
    // cleanly as interrupted so boot never dead-letters on an invalid signature.
    let is_terminal = create_input
        .get("lifecycle_state")
        .and_then(Value::as_str)
        .and_then(|s| RequestLifecycleState::parse(s).ok())
        .is_some_and(RequestLifecycleState::is_terminal);
    if !is_terminal {
        create_input.insert(
            "lifecycle_state".to_owned(),
            Value::String(RequestLifecycleState::Interrupted.as_str().to_owned()),
        );
        if create_input
            .get("terminal_output")
            .is_none_or(Value::is_null)
        {
            create_input.insert(
                "terminal_output".to_owned(),
                serde_json::to_value(TerminalOutput::NoMessage)?,
            );
        }
        if create_input
            .get("terminalized_at")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            create_input.insert(
                "terminalized_at".to_owned(),
                Value::String(chrono::Utc::now().to_rfc3339()),
            );
        }
        create_input.insert(
            "failure_reason".to_owned(),
            Value::String(
                "interrupted during store migration: client-signed request requires resubmission"
                    .to_owned(),
            ),
        );
    }
    Ok(())
}

fn signed_doc_id_changed(new_fields: &Map<String, Value>, old_fields: &Map<String, Value>) -> bool {
    const SIGNED_ID_FIELDS: &[&str] = &[
        "session_doc_id",
        "agent_doc_id",
        "retry_parent_request_doc_id",
        "caused_by_trigger_doc_id",
        "caused_by_source_doc_id",
        "caused_by_parent_request_doc_id",
        "caused_by_parent_tool_call_doc_id",
        "input",
    ];
    SIGNED_ID_FIELDS
        .iter()
        .any(|k| new_fields.get(*k) != old_fields.get(*k))
}

fn parse_admission_kind(raw: &str) -> Option<AgentRequestAdmissionKind> {
    serde_json::from_value(Value::String(raw.to_owned())).ok()
}

fn build_request_signing_payload(
    f: &Map<String, Value>,
    kind: AgentRequestAdmissionKind,
    signer_did: &str,
) -> Option<Vec<u8>> {
    let s = |k: &str| f.get(k).and_then(Value::as_str);
    let purpose = RequestPurpose::try_from(s("purpose")?).ok()?;
    let input: RequestInput = match f.get("input") {
        None | Some(Value::Null) => RequestInput::default(),
        Some(v) => serde_json::from_value(v.clone()).ok()?,
    };
    let runtime_source_kind = s("runtime_source_kind").and_then(|raw| {
        serde_json::from_value::<RuntimeInternalSourceKind>(Value::String(raw.to_owned())).ok()
    });
    let admission = AgentRequestAdmissionRecord {
        kind,
        signer_did: signer_did.to_owned(),
        signature: Vec::new(),
        enrollment_request_id: s("enrollment_request_id").map(str::to_owned),
        enrollment_request_digest: s("enrollment_request_digest").map(str::to_owned),
        enrollment_admin_did: s("enrollment_admin_did").map(str::to_owned),
        enrollment_authorization_sequence: f
            .get("enrollment_authorization_sequence")
            .and_then(Value::as_u64),
        enrollment_authorization_expires_at: s("enrollment_authorization_expires_at")
            .map(str::to_owned),
        runtime_issuer_did: s("runtime_issuer_did").map(str::to_owned),
        runtime_source_request_id: s("runtime_source_request_id").map(str::to_owned),
        runtime_source_kind,
    };
    let fields = AgentRequestSigningFields {
        request_id: s("request_id")?,
        purpose,
        node_did: s("node_did")?,
        requester_did: s("requester_did"),
        agent_did: s("agent_did")?,
        session_id: s("session_id")?,
        session_doc_id: s("session_doc_id"),
        agent_doc_id: s("agent_doc_id"),
        retry_parent_request: s("retry_parent_request"),
        retry_parent_request_doc_id: s("retry_parent_request_doc_id"),
        retry_root_request: s("retry_root_request"),
        retry_key: s("retry_key"),
        content: s("content").unwrap_or_default(),
        input: &input,
        execution_origin: s("execution_origin"),
        caused_by_trigger_id: s("caused_by_trigger_id"),
        caused_by_trigger_doc_id: s("caused_by_trigger_doc_id"),
        caused_by_trigger_kind: s("caused_by_trigger_kind"),
        caused_by_correlation: s("caused_by_correlation"),
        caused_by_trigger_context: s("caused_by_trigger_context"),
        caused_by_source_doc_id: s("caused_by_source_doc_id"),
        created_at: s("created_at")?,
        retry_count: f.get("retry_count").and_then(Value::as_i64),
        valid_until: s("valid_until"),
        request_hop: f
            .get("request_hop")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0),
        caused_by_parent_request_id: s("caused_by_parent_request_id"),
        caused_by_parent_request_doc_id: s("caused_by_parent_request_doc_id"),
        caused_by_parent_tool_call_id: s("caused_by_parent_tool_call_id"),
        caused_by_parent_tool_call_doc_id: s("caused_by_parent_tool_call_doc_id"),
        workspace_id: s("workspace_id"),
        workspace_owner_node_did: s("workspace_owner_node_did"),
        workspace_authority: s("workspace_authority"),
        workspace_seal_hash: s("workspace_seal_hash"),
    };
    Some(admission.signing_payload(&fields))
}
