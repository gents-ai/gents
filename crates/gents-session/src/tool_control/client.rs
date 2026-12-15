use anyhow::{Context, Result};
use serde::Deserialize;

use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;

pub mod send;

#[derive(Debug, thiserror::Error)]
pub enum ClientControlError {
    #[error("the signed control intent is not authorized")]
    NotAuthorized,
    #[error("the authenticated client cannot read this invocation")]
    NotFound,
    #[error("the requested invocation belongs to another runtime")]
    WrongNode,
    #[error("the control intent could not be saved or observed")]
    Unavailable(#[source] anyhow::Error),
    #[error("control intent {intent_doc_id} was saved but its agent grant is unconfirmed")]
    Unconfirmed {
        intent_doc_id: String,
        #[source]
        source: anyhow::Error,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct Invocation {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    pub node_did: String,
    pub agent_did: String,
    pub session_id: String,
    pub session_doc_id: String,
    pub request_doc_id: String,
    pub requester_did: Option<String>,
    pub tool_call_id: String,
}

/// Resolve the physical invocation as the client and sign the exact scope
/// before sending it to the runtime.
pub async fn prepare(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    node_did: &str,
    tool_call_doc_id: &str,
    expected: Option<(&str, &str)>,
    action: &str,
) -> Result<gents_protocol::process_control::ToolControlIntent, ClientControlError> {
    if access.actor_did().as_deref() != Some(signer.did()) {
        return Err(ClientControlError::NotAuthorized);
    }
    use gents_protocol::document_query::{
        fields::agent_tool_call as fields, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::doc_id()
            .field(fields::NODE_DID)
            .field(fields::AGENT_DID)
            .field(fields::SESSION_ID)
            .field(fields::SESSION_DOC_ID)
            .field(fields::REQUEST_DOC_ID)
            .field(fields::REQUESTER_DID)
            .field(fields::TOOL_CALL_ID),
    )
    .filter(Filter::eq(fields::DOC_ID, tool_call_doc_id))
    .limit(2)
    .render();
    let response = access
        .read(&query)
        .await
        .map_err(|error| ClientControlError::Unavailable(error.into()))?;
    let rows: Vec<Invocation> = serde_json::from_value(response["data"]["AgentToolCall"].clone())
        .map_err(|error| ClientControlError::Unavailable(error.into()))?;
    let [row] = rows.as_slice() else {
        return Err(ClientControlError::NotFound);
    };
    if row.node_did != node_did
        || expected
            .is_some_and(|(session, call)| row.session_id != session || row.tool_call_id != call)
    {
        return Err(ClientControlError::NotFound);
    }
    let mut intent = gents_protocol::process_control::ToolControlIntent {
        version: 1,
        intent_id: uuid::Uuid::new_v4().to_string(),
        client_did: signer.did().into(),
        node_did: row.node_did.clone(),
        agent_did: row.agent_did.clone(),
        session_id: row.session_id.clone(),
        session_doc_id: row.session_doc_id.clone(),
        request_doc_id: row.request_doc_id.clone(),
        requester_did: row.requester_did.clone(),
        tool_call_id: row.tool_call_id.clone(),
        tool_call_doc_id: row.doc_id.clone(),
        action: action.into(),
        signature: Vec::new(),
    };
    intent.signature = signer
        .sign(
            &intent
                .signing_payload()
                .map_err(|error| ClientControlError::Unavailable(error.into()))?,
        )
        .await
        .map_err(|error| ClientControlError::Unavailable(error.into()))?;
    intent
        .validate_shape()
        .map_err(|error| ClientControlError::Unavailable(error.into()))?;
    Ok(intent)
}

pub fn invocation_matches(
    row: &Invocation,
    intent: &gents_protocol::process_control::ToolControlIntent,
) -> bool {
    row.doc_id == intent.tool_call_doc_id
        && row.node_did == intent.node_did
        && row.agent_did == intent.agent_did
        && row.session_id == intent.session_id
        && row.session_doc_id == intent.session_doc_id
        && row.request_doc_id == intent.request_doc_id
        && row.requester_did == intent.requester_did
        && row.tool_call_id == intent.tool_call_id
}

pub fn signature_matches(
    intent: &gents_protocol::process_control::ToolControlIntent,
    actor: &str,
) -> bool {
    intent.validate_shape().is_ok()
        && actor == intent.client_did
        && intent.signing_payload().ok().is_some_and(|payload| {
            gents_store::identity::verify_did_signature(actor, &payload, &intent.signature)
                .unwrap_or(false)
        })
}

pub fn signed_invocation_authorized(
    intent: &gents_protocol::process_control::ToolControlIntent,
    actor: &str,
    action: &str,
    row: &Invocation,
) -> bool {
    signature_matches(intent, actor) && intent.action == action && invocation_matches(row, intent)
}

/// The client publishes its signed intent through its own client-signed
/// endpoint as the User (`Background.ProcessControl.ClientIntent`); the
/// runtime holds no client key and never writes an intent on a client's
/// behalf. The signed scope is checked against the client's own native ACP
/// read in the transaction that creates the intent. A held intent of the same
/// `(client_did, intent_id)` is observed, never created again
/// (`Background.ProcessControl.submitIntent`); that pair is a unique index, so
/// a concurrent twin aborts this transaction and the rebuilt attempt finds it.
pub async fn submit(
    access: &ConfigAccess,
    intent: &gents_protocol::process_control::ToolControlIntent,
) -> Result<String, ClientControlError> {
    let Some(actor) = access.actor_did() else {
        return Err(ClientControlError::NotAuthorized);
    };
    if !signature_matches(intent, &actor) {
        return Err(ClientControlError::NotAuthorized);
    }
    let actor = identity::Did::new(&actor)
        .map_err(|error| ClientControlError::Unavailable(error.into()))?;
    let signed = serde_json::to_string(intent)
        .map_err(|error| ClientControlError::Unavailable(error.into()))?;
    let (document, created) = access.transact_signed_conflict_rebuild("tool_control.submit", |txn| {
        let signed = &signed;
        let actor = &actor;
        Box::pin(async move {
            let prior = {
                use gents_protocol::document_query::{fields::agent_tool_control as fields, Filter, Query, Selection};
                let query = Query::select(Selection::doc_id().field(fields::INTENT_JSON))
                    .filter(Filter::eq(fields::INTENT_ID, &intent.intent_id))
                    .filter(Filter::eq(fields::CLIENT_DID, actor.as_str()))
                    .render();
                txn.run(&query).await?
            };
            let rows = prior["data"]["AgentToolControl"].as_array().context("control identity query omitted rows")?;
            for row in rows {
                let id = row["_docID"].as_str().context("control intent lacks document ID")?;
                let owners = txn.document_owners("AgentToolControl", &[id.to_owned()]).await?;
                if owners.len() == 1 && owners[0].owner.as_ref().map(identity::Did::as_str) == Some(actor.as_str()) {
                    anyhow::ensure!(row["intent_json"].as_str() == Some(signed.as_str()), "control intent identity is bound to different input");
                    return Ok(Some((id.to_owned(), false)));
                }
            }
            let result = {
                use gents_protocol::document_query::{fields::agent_tool_call as fields, Filter, Query, Selection};
                let query = Query::select(
                    Selection::doc_id()
                        .field(fields::NODE_DID)
                        .field(fields::AGENT_DID)
                        .field(fields::SESSION_ID)
                        .field(fields::SESSION_DOC_ID)
                        .field(fields::REQUEST_DOC_ID)
                        .field(fields::REQUESTER_DID)
                        .field(fields::TOOL_CALL_ID),
                )
                .filter(Filter::eq(fields::DOC_ID, &intent.tool_call_doc_id))
                .limit(2)
                .render();
                txn.run(&query).await?
            };
            let rows: Vec<Invocation> = serde_json::from_value(result["data"]["AgentToolCall"].clone())?;
            let [row] = rows.as_slice() else { return Ok(None); };
            if !signed_invocation_authorized(intent, actor.as_str(), &intent.action, row) { return Ok(None); }
            let created = txn.execute_client_signed_create(
                "mutation($input: AgentToolControlMutationInputArg!) { create_AgentToolControl(input: $input) { _docID } }",
                &serde_json::json!({"input": {
                    "intent_id": intent.intent_id, "intent_json": signed, "client_did": intent.client_did,
                    "agent_did": intent.agent_did, "node_did": intent.node_did, "session_id": intent.session_id,
                    "session_doc_id": intent.session_doc_id, "requester_did": intent.requester_did,
                    "request_doc_id": intent.request_doc_id, "tool_call_id": intent.tool_call_id,
                    "tool_call_doc_id": intent.tool_call_doc_id, "action": intent.action, "state": "pending"
                }}),
                gents_protocol::schemas::AGENT_TOOL_CONTROL,
            ).await?;
            let doc_id = gents_store::graphql::created_doc_id(&created, "AgentToolControl")?;
            txn.add_actor_relationship("AgentToolControl", &doc_id, "working_agent", &identity::Did::new(&intent.agent_did)?).await?;
            Ok::<_, anyhow::Error>(Some((doc_id, true)))
        })
    }).await.map_err(ClientControlError::Unavailable)?.ok_or(ClientControlError::NotFound)?;
    if !created {
        return Err(ClientControlError::Unconfirmed {
            intent_doc_id: document,
            source: anyhow::anyhow!("an existing signed intent requires observation"),
        });
    }
    Ok(document)
}

#[derive(Debug, thiserror::Error)]
pub enum ClientControlObservationError {
    #[error("control receipt is unavailable or invalid")]
    Unavailable(#[source] anyhow::Error),
}

/// Verify the selected agent's signature and physical invocation binding using
/// only the authenticated client's native reads.
pub async fn read_receipt(
    access: &ConfigAccess,
    node_did: &str,
    intent_doc_id: &str,
    tool_call_doc_id: &str,
    action: &str,
) -> Result<
    Option<gents_protocol::process_control::ToolControlReceipt>,
    ClientControlObservationError,
> {
    read_receipt_inner(access, node_did, intent_doc_id, tool_call_doc_id, action)
        .await
        .map_err(ClientControlObservationError::Unavailable)
}

async fn read_receipt_inner(
    access: &ConfigAccess,
    node_did: &str,
    intent_doc_id: &str,
    tool_call_doc_id: &str,
    action: &str,
) -> Result<Option<gents_protocol::process_control::ToolControlReceipt>> {
    use gents_protocol::process_control::ToolControlReceipt;
    let actor = access
        .actor_did()
        .context("control receipt requires an authenticated actor")?;
    let query = {
        use gents_protocol::document_query::{
            fields::{
                agent_tool_call as tool_call, agent_tool_control as control,
                agent_tool_control_claim as control_claim,
            },
            Filter, Query, QuerySet, Selection,
        };
        let control_row = Query::select(
            Selection::doc_id()
                .field(control::CLIENT_DID)
                .field(control::AGENT_DID)
                .field(control::NODE_DID)
                .field(control::SESSION_ID)
                .field(control::SESSION_DOC_ID)
                .field(control::REQUEST_DOC_ID)
                .field(control::TOOL_CALL_ID)
                .field(control::TOOL_CALL_DOC_ID)
                .field(control::ACTION)
                .field(control::OUTCOME_JSON),
        )
        .filter(Filter::eq(control::DOC_ID, intent_doc_id))
        .limit(2);
        let tool_row = Query::select(
            Selection::doc_id()
                .field(tool_call::NODE_DID)
                .field(tool_call::AGENT_DID)
                .field(tool_call::SESSION_ID)
                .field(tool_call::SESSION_DOC_ID)
                .field(tool_call::REQUEST_DOC_ID)
                .field(tool_call::TOOL_CALL_ID),
        )
        .filter(Filter::eq(tool_call::DOC_ID, tool_call_doc_id))
        .limit(2);
        let claim_rows = Query::select(
            Selection::new()
                .field(control_claim::AGENT_DID)
                .field(control_claim::RECEIPT_JSON),
        )
        .filter(Filter::eq(control_claim::INTENT_DOC_ID, intent_doc_id));
        QuerySet::new()
            .plain(&control_row)
            .plain(&tool_row)
            .plain(&claim_rows)
            .render()
    };
    let response = access.read(&query).await?;
    let intents = response["data"]["AgentToolControl"]
        .as_array()
        .context("control intent observation omitted rows")?;
    let tools = response["data"]["AgentToolCall"]
        .as_array()
        .context("control invocation observation omitted rows")?;
    let ([intent], [tool]) = (intents.as_slice(), tools.as_slice()) else {
        anyhow::bail!("control intent or invocation is no longer visible");
    };
    let field = |value: &serde_json::Value, name: &str| -> Result<String> {
        Ok(value[name]
            .as_str()
            .with_context(|| format!("control observation omitted {name}"))?
            .to_owned())
    };
    let claims = response["data"]["AgentToolControlClaim"]
        .as_array()
        .context("control claim observation omitted rows")?;

    anyhow::ensure!(
        field(intent, "_docID")? == intent_doc_id
            && field(intent, "client_did")? == actor.as_str()
            && field(intent, "node_did")? == node_did
            && field(intent, "tool_call_doc_id")? == tool_call_doc_id
            && field(intent, "action")? == action
            && field(tool, "_docID")? == tool_call_doc_id
            && field(tool, "node_did")? == node_did,
        "control intent is bound to a different request"
    );
    for key in [
        "agent_did",
        "session_id",
        "session_doc_id",
        "request_doc_id",
        "tool_call_id",
    ] {
        anyhow::ensure!(
            field(intent, key)? == field(tool, key)?,
            "control invocation scope changed"
        );
    }
    let validate = |raw: &str| -> Result<ToolControlReceipt> {
        let receipt: ToolControlReceipt = serde_json::from_str(raw)?;
        let expected = ToolControlReceipt {
            version: 1,
            intent_doc_id: intent_doc_id.into(),
            client_did: actor.clone(),
            agent_did: field(tool, "agent_did")?,
            node_did: node_did.into(),
            session_id: field(tool, "session_id")?,
            session_doc_id: field(tool, "session_doc_id")?,
            request_doc_id: field(tool, "request_doc_id")?,
            tool_call_id: field(tool, "tool_call_id")?,
            tool_call_doc_id: tool_call_doc_id.into(),
            action: action.into(),
            outcome: receipt.outcome.clone(),
            signature: Vec::new(),
        };
        receipt.validate_for(&expected)?;
        anyhow::ensure!(
            gents_store::identity::verify_did_signature(
                &receipt.agent_did,
                &receipt.signing_payload()?,
                &receipt.signature
            )?,
            "control receipt has no verified agent signature"
        );
        Ok(receipt)
    };
    if let Some(raw) = intent["outcome_json"].as_str() {
        return Ok(Some(validate(raw)?));
    }
    for claim in claims {
        if claim["agent_did"].as_str() != tool["agent_did"].as_str() {
            continue;
        }
        if let Some(receipt) = claim["receipt_json"]
            .as_str()
            .and_then(|raw| validate(raw).ok())
        {
            return Ok(Some(receipt));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod signed_conformance {
    use super::*;
    use gents_protocol::process_control::ToolControlIntent;

    #[nuclei::test]
    async fn generated_signed_control_scope_binds_client_and_physical_targets() {
        let directory = tempfile::tempdir().unwrap();
        let client = gents_store::identity::KeyIdentity::load_or_create(
            directory.path().join("client.key"),
            None,
        )
        .unwrap();
        let other = gents_store::identity::KeyIdentity::load_or_create(
            directory.path().join("other.key"),
            None,
        )
        .unwrap();
        let row = Invocation {
            doc_id: "tool-doc".into(),
            node_did: "node".into(),
            agent_did: "agent".into(),
            session_id: "session".into(),
            session_doc_id: "session-doc".into(),
            request_doc_id: "request-doc".into(),
            requester_did: Some("requester".into()),
            tool_call_id: "call".into(),
        };
        for case in gents_lean_vocab::families::native_refinement_signed_control::cases() {
            let case_input = &case.input;
            let signer = if case_input.author == "client" {
                &client
            } else {
                &other
            };
            let mut intent = ToolControlIntent {
                version: 1,
                intent_id: "unique".into(),
                client_did: signer.did().into(),
                node_did: case_input.node.clone(),
                agent_did: case_input.agent.clone(),
                session_id: "session".into(),
                session_doc_id: case_input.session.clone(),
                request_doc_id: case_input.request.clone(),
                requester_did: Some("requester".into()),
                tool_call_id: case_input.call.clone(),
                tool_call_doc_id: case_input.document.clone(),
                action: case_input.action.clone(),
                signature: Vec::new(),
            };
            intent.signature = signer
                .sign(&intent.signing_payload().unwrap())
                .await
                .unwrap();
            if !case_input.signature_valid {
                intent.signature[0] ^= 1;
            }
            case.check(signed_invocation_authorized(
                &intent,
                client.did(),
                "process_stop",
                &row,
            ));
        }
    }
}
