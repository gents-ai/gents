use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use gents_protocol::session_input_edit::{
    SessionInputEdit, SessionInputEditOutcome, SessionInputEditReceipt, SESSION_INPUT_EDIT_VERSION,
};

#[cfg(test)]
use super::session_commands::run_session_command_reconciler_with_agents;
use gents_protocol::session_command_row::{CommandRow, FIELDS};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, IdempotentTransactionRetry};
#[cfg(test)]
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;

pub(super) async fn verified_receipt(
    identity: &dyn NodeIdentity,
    command: &SessionInputEdit,
    raw: Option<&str>,
) -> Result<Option<SessionInputEditReceipt>> {
    let Some(receipt) =
        raw.and_then(|raw| serde_json::from_str::<SessionInputEditReceipt>(raw).ok())
    else {
        return Ok(None);
    };
    if receipt.validate_for(command).is_err()
        || !matches!(
            identity
                .verify(
                    &receipt.node_did,
                    &receipt.signing_payload(),
                    &receipt.signature,
                )
                .await,
            Ok(true)
        )
    {
        return Ok(None);
    }
    Ok(Some(receipt))
}

/// The reason a stored command is rejected for, when the writes it carries
/// for its User are refused (`Identity.SessionInputEdit.answer`).
fn answer(
    admission: Result<(), gents_store::config_client::user_write::UserWriteRefusal>,
) -> Option<String> {
    admission.err().map(|refusal| {
        tracing::info!(%refusal, "stored command refused before any write");
        gents_protocol::failure_text::REFUSED_FOR_A_PERSON.to_owned()
    })
}

/// Whether each replacement the command creates for its User may be made with
/// the credentials the command carries for it, asked before anything is
/// written.
async fn admit_replacements(
    txn: &ConfigApplyTxn<'_>,
    command: &SessionInputEdit,
    graphs: &[Arc<db::block::builder::VerifiedClientCreate>],
) -> Result<Result<(), gents_store::config_client::user_write::UserWriteRefusal>> {
    for (index, (create, graph)) in command.replacements.iter().zip(graphs).enumerate() {
        let credentials = command
            .replacement_credentials
            .get(index)
            .map_or(&[][..], Vec::as_slice);
        if let Err(refusal) = txn.admit_stored_user_create(create, graph.doc_id(), credentials)? {
            return Ok(Err(refusal));
        }
    }
    Ok(Ok(()))
}

async fn intrinsic_rejection(
    identity: &dyn NodeIdentity,
    command: &SessionInputEdit,
) -> Option<String> {
    if let Err(error) = command.validate_shape() {
        return Some(error.to_string());
    }
    if command.node_did != identity.did() {
        return Some("edit targets another node".into());
    }
    if !matches!(
        identity
            .verify(
                &command.requester_did,
                &command.signing_payload(),
                &command.signature,
            )
            .await,
        Ok(true)
    ) {
        return Some("invalid edit author signature".into());
    }
    None
}

async fn authority_rejection(
    txn: &ConfigApplyTxn<'_>,
    command: &SessionInputEdit,
) -> Result<Option<String>> {
    use gents_protocol::document_query::{
        fields::{agent as agent_fields, agent_session as session_fields},
        filed_under_session, Filter, Query, Selection,
    };
    // P2P carries no session edit, so a command naming a requester peer
    // arrived outside the direct client-signed path and fails closed.
    if command.requester_peer_id.is_some() {
        return Ok(Some("remote session edits are not accepted".into()));
    }
    let expected_admission = gents_protocol::request_admission::AgentRequestAdmissionRecord::client(
        &command.requester_did,
    );
    for replacement in &command.replacements {
        let mut actual = replacement.admission.clone();
        actual.signature.clear();
        if actual != expected_admission {
            return Ok(Some(
                "replacement admission does not match current author authority".into(),
            ));
        }
    }
    let Some(session) = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn,
        &command.node_did,
        &command.session_id,
    )
    .await?
    else {
        // Processing is reached only once the command's physical session was
        // observed as this Agent's, so an unresolved logical ID is a binding
        // mismatch, not a missing replica.
        return Ok(Some(
            "edit physical targets do not match the canonical session".into(),
        ));
    };
    let Some((agent_doc, _)) = gents_documents::read_desired_state_record_in_txn(
        txn,
        gents_store::collection::Collection::Agent,
        &command.node_did,
        &command.agent_did,
    )
    .await?
    else {
        anyhow::bail!("edit Agent unavailable")
    };
    if session.doc_id != command.session_doc_id
        || session.session.agent_did != command.agent_did
        || agent_doc != command.agent_doc_id
        || txn.actor_did() != Some(command.agent_did.as_str())
    {
        return Ok(Some(
            "edit physical targets do not match the canonical session".into(),
        ));
    }
    let requester = session.session.requester_did.as_deref();
    if requester.is_none()
        || command
            .replacements
            .iter()
            .any(|replacement| Some(replacement.requester_did.as_str()) != requester)
    {
        return Ok(Some(
            "replacement changed canonical session provenance".into(),
        ));
    }
    let rendered = Query::select(Selection::doc_id().field(session_fields::RELATIONSHIPS_PENDING))
        .filter(Filter::eq(session_fields::DOC_ID, &command.session_doc_id))
        .limit(2)
        .render();
    let response = txn.run(&rendered).await?;
    let sessions = response["data"]["AgentSession"]
        .as_array()
        .context("edit session readiness unavailable")?;
    anyhow::ensure!(
        sessions.len() == 1
            && sessions[0]["_docID"].as_str() == Some(command.session_doc_id.as_str())
            && sessions[0]["relationships_pending"] == false,
        "edit session relationships unavailable"
    );
    let rendered = Query::select(
        Selection::doc_id()
            .field(agent_fields::NODE_DID)
            .field(agent_fields::AGENT_DID)
            .field(agent_fields::ENABLED),
    )
    .filter(Filter::eq(agent_fields::DOC_ID, &command.agent_doc_id))
    .limit(2)
    .render();
    let response = txn.run(&rendered).await?;
    let agents = response["data"]["Agent"]
        .as_array()
        .context("edit Agent observation unavailable")?;
    let [agent] = agents.as_slice() else {
        anyhow::bail!("edit Agent observation ambiguous")
    };
    if agent["_docID"].as_str() != Some(command.agent_doc_id.as_str())
        || agent["node_did"].as_str() != Some(command.node_did.as_str())
        || agent["agent_did"].as_str() != Some(command.agent_did.as_str())
        || agent["enabled"].as_bool() == Some(false)
    {
        return Ok(Some("edit is not authorized".into()));
    }
    let subject = ::identity::Did::new(&command.requester_did)?;
    let named = |permission: &str| defra_node::DocumentAccessMode::Named {
        permission: permission.to_owned(),
        node_permission: acp::nac::NodePermission::DocumentUpdate,
    };
    for (collection, docs, permission) in [
        (
            "AgentSession",
            vec![command.session_doc_id.clone()],
            "update",
        ),
        ("Agent", vec![command.agent_doc_id.clone()], "invoke"),
        (
            "AgentRequest",
            command.edit.selected_request_doc_ids.clone(),
            "update",
        ),
    ] {
        if !txn
            .actor_holds_document_permission(&subject, collection, &docs, named(permission))
            .await?
        {
            return Ok(Some("edit is not authorized".into()));
        }
    }
    if let Some(owner) = &command.expected_turn_doc_id {
        use gents_protocol::document_query::fields::agent_request as request;
        use gents_protocol::request_lifecycle::RequestLifecycleState;
        let query = Query::select(
            Selection::doc_id()
                .field(request::LIFECYCLE_STATE)
                .field(request::INTERRUPT_GENERATION),
        )
        .filter(Filter::eq(request::DOC_ID, owner))
        .filter(Filter::eq(request::NODE_DID, &command.node_did))
        .filter(filed_under_session(&command.node_did, &command.session_id))
        .filter(Filter::eq(request::SESSION_ID, &command.session_id))
        .filter(Filter::eq(request::AGENT_DID, &command.agent_did))
        .filter(Filter::eq(
            request::REQUESTER_DID,
            requester.expect("checked above"),
        ))
        .limit(2)
        .render();
        let observed = txn.run(&query).await?;
        let rows = observed["data"]["AgentRequest"]
            .as_array()
            .context("edit turn observation unavailable")?;
        if !matches!(rows.as_slice(), [row] if row["_docID"].as_str() == Some(owner.as_str()) &&
            row["lifecycle_state"].as_str().and_then(|s| RequestLifecycleState::parse(s).ok())
                .is_some_and(RequestLifecycleState::is_unsettled_execution))
            || gents_session::request::interrupt::request_interrupted_at_in_txn(
                txn,
                &command.node_did,
                &command.session_id,
                rows[0]["interrupt_generation"].as_i64(),
            )
            .await?
            .is_some()
        {
            return Ok(Some(
                "The running turn changed. The message remains queued.".into(),
            ));
        }
    }
    Ok(None)
}

/// The working Agent of the physical session the signed intent names, when its
/// logical session ID does not resolve. That Agent answers the mismatch; a
/// physical session that is not observable leaves the command undecided.
async fn physical_session_agent(
    txn: &ConfigApplyTxn<'_>,
    row: &CommandRow,
) -> Result<Option<String>> {
    use gents_protocol::document_query::{
        fields::agent_session as session_fields, Filter, Query, Selection,
    };
    let Ok(command) = serde_json::from_str::<SessionInputEdit>(&row.intent_json) else {
        return Ok(None);
    };
    let rendered = Query::select(
        Selection::new()
            .field(session_fields::NODE_DID)
            .field(session_fields::AGENT_DID),
    )
    .filter(Filter::eq(session_fields::DOC_ID, &command.session_doc_id))
    .limit(2)
    .render();
    let response = txn.run(&rendered).await?;
    let sessions = response["data"]["AgentSession"]
        .as_array()
        .context("edit physical session observation unavailable")?;
    let [session] = sessions.as_slice() else {
        return Ok(None);
    };
    Ok(
        (session["node_did"].as_str() == Some(row.node_did.as_str()))
            .then(|| session["agent_did"].as_str().map(str::to_owned))
            .flatten(),
    )
}

async fn verified_graphs(
    command: &SessionInputEdit,
    ids: &'static gents_protocol::schemas::HomePolicyIds,
) -> Result<Result<Vec<Arc<db::block::builder::VerifiedClientCreate>>, String>> {
    let mut result = Vec::with_capacity(command.replacements.len());
    for (create, evidence) in command
        .replacements
        .iter()
        .zip(&command.replacement_evidence)
    {
        let input = match gents_store::config_client::client_request_input(create) {
            Ok(input) => input,
            Err(_) => return Ok(Err("invalid replacement input".into())),
        };
        let graph =
            match gents_store::config_client::verify_request_evidence(input, evidence.clone(), ids)
                .await
            {
                Ok(graph) => graph,
                Err(
                    gents_store::config_client::ConfigClientError::ClientAgentGraph(_)
                    | gents_store::config_client::ConfigClientError::Json(_),
                ) => return Ok(Err("invalid replacement evidence".into())),
                Err(error) => return Err(error.into()),
            };
        if graph.signer_did() != command.requester_did {
            return Ok(Err("replacement signer differs from edit author".into()));
        }
        result.push(Arc::new(graph));
    }
    Ok(Ok(result))
}

async fn replacements_were_applied(
    txn: &ConfigApplyTxn<'_>,
    command: &SessionInputEdit,
    docs: &[String],
) -> Result<bool> {
    use gents_protocol::document_query::{
        fields::agent_request as request, Filter, Query, Selection,
    };
    for (index, old) in command.edit.selected_request_doc_ids.iter().enumerate() {
        let rendered = Query::select(
            Selection::doc_id()
                .field(request::LIFECYCLE_STATE)
                .field(request::SUPERSEDED_BY_REQUEST_DOC_ID)
                .field(request::FAILURE_REASON),
        )
        .filter(Filter::eq(request::DOC_ID, old))
        .limit(2)
        .render();
        let response = txn.run(&rendered).await?;
        let rows = response["data"]["AgentRequest"]
            .as_array()
            .context("selected request observation unavailable")?;
        let [row] = rows.as_slice() else {
            return Ok(false);
        };
        let applied = match docs.get(index) {
            Some(doc) => {
                row["lifecycle_state"] == "superseded"
                    && row["superseded_by_request_doc_id"].as_str() == Some(doc)
            }
            None => {
                row["lifecycle_state"] == "interrupted"
                    && row["failure_reason"].as_str()
                        == Some(gents_session::request::lifecycle::REMOVED_REASON)
            }
        };
        if !applied {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn signed_receipt(
    identity: &dyn NodeIdentity,
    command: &SessionInputEdit,
    outcome: SessionInputEditOutcome,
    reason: String,
    request_doc_ids: Vec<String>,
) -> Result<SessionInputEditReceipt> {
    let request_ids = if outcome == SessionInputEditOutcome::Applied {
        command
            .replacements
            .iter()
            .map(|create| create.request_id.clone())
            .collect()
    } else {
        Vec::new()
    };
    let mut receipt = SessionInputEditReceipt {
        version: SESSION_INPUT_EDIT_VERSION,
        command_id: command.command_id.clone(),
        command_digest: command.computed_digest(),
        requester_did: command.requester_did.clone(),
        node_did: command.node_did.clone(),
        session_id: command.session_id.clone(),
        outcome,
        reason,
        request_doc_ids,
        request_ids,
        processed_at: Utc::now().to_rfc3339(),
        signature: Vec::new(),
    };
    receipt.signature = identity.sign(&receipt.signing_payload()).await?;
    receipt.validate_shape()?;
    Ok(receipt)
}

/// Applies or answers one command. Returns its `issued_at` when the command is
/// not yet valid on this clock, so the caller can retry it then.
pub(crate) async fn process_command(
    node: &Arc<EmbeddedNode>,
    identity: &Arc<dyn NodeIdentity>,
    doc_id: &str,
    agent_identity: &dyn NodeIdentity,
) -> Result<Option<DateTime<Utc>>> {
    process_command_with_now(node, identity, doc_id, agent_identity, None).await
}

#[cfg(test)]
pub(crate) async fn process_command_at(
    node: &Arc<EmbeddedNode>,
    identity: &Arc<dyn NodeIdentity>,
    doc_id: &str,
    agent_identity: &dyn NodeIdentity,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>> {
    process_command_with_now(node, identity, doc_id, agent_identity, Some(now)).await
}

async fn process_command_with_now(
    node: &Arc<EmbeddedNode>,
    identity: &Arc<dyn NodeIdentity>,
    doc_id: &str,
    agent_identity: &dyn NodeIdentity,
    now_override: Option<DateTime<Utc>>,
) -> Result<Option<DateTime<Utc>>> {
    use gents_protocol::document_query::{
        fields::agent_session_input_edit as edit_fields, filed_under_session, Filter, Input, Query,
        Selection, Update,
    };
    let actor = ::identity::Did::new(agent_identity.did())?;
    let access = ConfigAccess::local_managed_agent(node.clone(), actor.clone(), agent_identity)?;
    access.transact_idempotent(IdempotentTransactionRetry::Standard,
        "queue.apply_signed_edit", |txn| {
        let actor = &actor;
        Box::pin(async move {
            let rendered = Query::select(Selection::owned(FIELDS)).filter(Filter::eq(edit_fields::DOC_ID, doc_id)).render();
            let response = txn.run(&rendered).await?;
            let rows: Vec<CommandRow> = serde_json::from_value(response["data"]["AgentSessionInputEdit"].clone())?;
            let [row] = rows.as_slice() else {
                anyhow::ensure!(rows.is_empty(), "edit command is ambiguous");
                return Ok(None);
            };
            if row.node_did != identity.did() {
                return Ok(None);
            }
            let working_agent = match gents_store::config_client::agent_session::load_agent_session_owner_in_txn(txn, &row.node_did, &row.session_id).await? {
                Some(session) => session.session.agent_did,
                None => match physical_session_agent(txn, row).await? {
                    Some(agent) => agent,
                    None => return Ok(None),
                },
            };
            if working_agent != actor.as_str() { return Ok(None); }
            let command: SessionInputEdit = serde_json::from_str(&row.intent_json)?;
            anyhow::ensure!(row.command_id == command.command_id && row.node_did == command.node_did
                && row.requester_did == command.requester_did && row.requester_peer_id == command.requester_peer_id
                && row.session_id == command.session_id, "edit immutable scope disagrees with signed intent");
            if verified_receipt(identity.as_ref(), &command, row.receipt_json.as_deref()).await?.is_some() { return Ok(None); }
            let rendered = Query::select(Selection::doc_id().field(edit_fields::COMMAND_ID))
                .filter(filed_under_session(&row.node_did, &row.session_id))
                .filter(Filter::eq(edit_fields::REQUESTER_DID, &row.requester_did))
                .render();
            let twins = txn.run(&rendered).await?;
            let twins = twins["data"]["AgentSessionInputEdit"].as_array().context("missing command identity query")?;
            if twins.iter().any(|twin| twin["command_id"].as_str() == Some(command.command_id.as_str()) && twin["_docID"].as_str() != Some(row.doc_id.as_str())) {
                tracing::debug!(command_doc_id = doc_id, command_id = %command.command_id, "edit command identity collides; leaving it unanswered");
                return Ok(None);
            }
            let intrinsic = intrinsic_rejection(identity.as_ref(), &command).await;
            let owners = txn.document_owners("AgentSessionInputEdit", std::slice::from_ref(&row.doc_id)).await?;
            let owner = owners.first().and_then(|entry| entry.owner.as_ref())
                .context("edit command owner unavailable")?;
            anyhow::ensure!(owners.len() == 1 && owners[0].visible && owners[0].doc_id == row.doc_id,
                "edit command owner unavailable or ambiguous");
            let owner_matches = owner.as_str() == command.requester_did;
            let graphs = if intrinsic.is_none() && owner_matches {
                Some(verified_graphs(&command, txn.home_policy_ids().await?).await?)
            } else { None };
            let (outcome, reason, request_doc_ids) = if let Some(reason) = intrinsic {
                (SessionInputEditOutcome::Rejected, reason, Vec::new())
            } else if !owner_matches {
                (SessionInputEditOutcome::Rejected, "edit author differs from native owner".into(), Vec::new())
            } else if let Some(Err(reason)) = graphs.as_ref() {
                (SessionInputEditOutcome::Rejected, reason.clone(), Vec::new())
            } else {
                let graphs = graphs.as_ref().and_then(|result| result.as_ref().ok()).context("verified graphs unavailable")?;
                let expected: Vec<String> = graphs.iter().map(|graph| graph.doc_id().to_owned()).collect();
                match gents_session::request::lifecycle::queue::persisted_replacements_in_txn(txn, &command.node_did, &command.replacements, Some(&expected)).await? {
                    gents_session::request::lifecycle::queue::PersistedReplacements::Exact(ids) => {
                        if replacements_were_applied(txn, &command, &ids).await? {
                            (SessionInputEditOutcome::Applied, String::new(), ids)
                        } else {
                            (SessionInputEditOutcome::Rejected, "replacement state conflicts with edit".into(), Vec::new())
                        }
                    }
                    gents_session::request::lifecycle::queue::PersistedReplacements::Conflicting =>
                        (SessionInputEditOutcome::Rejected, "replacement identity conflicts with edit".into(), Vec::new()),
                    gents_session::request::lifecycle::queue::PersistedReplacements::None => {
                        if command.replacements.is_empty()
                            && gents_session::request::lifecycle::queue::pending_removal_completed_in_txn(
                                txn,
                                &command.node_did,
                                &command.session_id,
                                &command.requester_did,
                                &command.edit,
                            )
                            .await?
                        {
                            (SessionInputEditOutcome::Applied, String::new(), Vec::new())
                        } else {
                        let now = now_override.unwrap_or_else(Utc::now);
                        let issued_at = DateTime::parse_from_rfc3339(&command.issued_at)?.with_timezone(&Utc);
                        if now < issued_at { return Ok(Some(issued_at)); }
                        let rejection = if now >= DateTime::parse_from_rfc3339(&command.expires_at)? {
                            Some("edit intent has expired".into())
                        } else { authority_rejection(txn, &command).await? };
                        let rejection = match rejection {
                            None => answer(admit_replacements(txn, &command, graphs).await?),
                            other => other,
                        };
                        match rejection {
                            Some(reason) => (SessionInputEditOutcome::Rejected, reason, Vec::new()),
                            None => {
                                let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(txn, &command.node_did, &command.session_id).await?.context("validated session disappeared")?;
                                let requester = session.session.requester_did.context("validated session lacks requester provenance")?;
                                match gents_session::request::lifecycle::queue::validate_pending_user_edit_in_txn(txn, &command.node_did, &command.session_id,
                                    &requester, &command.requester_did, &command.edit, &command.replacements).await? {
                                    Err(reason) => (SessionInputEditOutcome::Rejected, reason, Vec::new()),
                                    Ok(validated) => (SessionInputEditOutcome::Applied, String::new(),
                                        gents_session::request::lifecycle::queue::apply_pending_user_edit_in_txn(txn, validated, graphs).await?.request_doc_ids),
                                }
                            }
                        }
                        }
                    }
                }
            };
            let receipt = signed_receipt(identity.as_ref(), &command, outcome, reason, request_doc_ids).await?;
            let rendered = Update::doc(row.doc_id.as_str(), Input::new().set(edit_fields::RECEIPT_JSON, serde_json::to_string(&receipt)?)).render();
            let written = txn.run(&rendered).await?;
            anyhow::ensure!(written["data"]["update_AgentSessionInputEdit"].as_array().is_some_and(|rows| rows.len() == 1 && rows[0]["_docID"].as_str() == Some(row.doc_id.as_str())), "edit receipt write lost its command");
            Ok(None)
        })
    }).await
}

#[cfg(test)]
async fn test_signed_replacement_fields(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    node_did: &str,
    session_id: &str,
    replacements: &[gents_protocol::request_admission::AgentRequestCreate],
) -> (String, String, String, Vec<serde_json::Value>) {
    let (session_doc, agent_did, agent_doc) = access
        .transact_readonly("test.edit.targets", |txn| {
            Box::pin(async move {
                let session =
                    gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn, node_did, session_id,
                    )
                    .await?
                    .context("test session missing")?;
                let (agent, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Agent,
                    node_did,
                    &session.session.agent_did,
                )
                .await?
                .context("test Agent missing")?;
                Ok::<_, anyhow::Error>((session.doc_id, session.session.agent_did, agent))
            })
        })
        .await
        .unwrap();
    let mut evidence = Vec::new();
    for create in replacements {
        evidence.push(
            gents_store::config_client::prepare_request_evidence(
                signer,
                gents_store::config_client::client_request_input(create).unwrap(),
                gents_protocol::schemas::HomePolicyIds::node_store(),
            )
            .await
            .unwrap(),
        );
    }
    (session_doc, agent_did, agent_doc, evidence)
}

#[cfg(test)]
mod answer_conformance;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod verified_graph_tests;
