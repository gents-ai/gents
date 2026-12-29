use std::sync::Arc;

use anyhow::{Context, Result};
use defra_node::Node as EmbeddedNode;
use serde::Deserialize;

use gents_store::agent_identity_watch::AgentIdentityWatch;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;

use gents_session::tool_control::client::{
    signature_matches, signed_invocation_authorized, Invocation,
};

#[derive(Debug, Deserialize)]
pub struct Intent {
    #[serde(rename = "_docID")]
    doc_id: String,
    intent_id: String,
    intent_json: String,
    client_did: String,
    agent_did: String,
    node_did: String,
    session_id: String,
    session_doc_id: String,
    request_doc_id: String,
    requester_did: Option<String>,
    tool_call_id: String,
    tool_call_doc_id: String,
    action: String,
    state: String,
    #[serde(skip)]
    claim_doc_id: String,
    #[serde(skip)]
    existing_receipt: Option<String>,
}

async fn signed_receipt(
    intent: &Intent,
    outcome: gents_protocol::process_control::ToolControlReceiptOutcome,
    signer: &gents_store::identity::ManagedAgentSigner,
) -> Result<String> {
    anyhow::ensure!(
        signer.did() == intent.agent_did,
        "tool control receipt signer differs from selected Agent"
    );
    use gents_protocol::process_control::ToolControlReceipt;
    let mut receipt = ToolControlReceipt {
        version: 1,
        intent_doc_id: intent.doc_id.clone(),
        client_did: intent.client_did.clone(),
        agent_did: intent.agent_did.clone(),
        node_did: intent.node_did.clone(),
        session_id: intent.session_id.clone(),
        session_doc_id: intent.session_doc_id.clone(),
        request_doc_id: intent.request_doc_id.clone(),
        tool_call_id: intent.tool_call_id.clone(),
        tool_call_doc_id: intent.tool_call_doc_id.clone(),
        action: intent.action.clone(),
        outcome,
        signature: Vec::new(),
    };
    receipt.signature = signer.sign(&receipt.signing_payload()?).await?;
    Ok(serde_json::to_string(&receipt)?)
}

async fn client_authority(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    intent: &Intent,
    agent_doc: &str,
) -> Result<Option<bool>> {
    let subject = identity::Did::new(&intent.client_did)?;
    let named = |permission: &str, node_permission| defra_node::DocumentAccessMode::Named {
        permission: permission.into(),
        node_permission,
    };
    let read = txn
        .actor_holds_document_permission(
            &subject,
            "AgentToolCall",
            std::slice::from_ref(&intent.tool_call_doc_id),
            named("read", acp::nac::NodePermission::DocumentRead),
        )
        .await?;
    let update = txn
        .actor_holds_document_permission(
            &subject,
            "AgentSession",
            std::slice::from_ref(&intent.session_doc_id),
            named("update", acp::nac::NodePermission::DocumentUpdate),
        )
        .await?;
    let invoke = txn
        .actor_holds_document_permission(
            &subject,
            "Agent",
            &[agent_doc.to_owned()],
            named("invoke", acp::nac::NodePermission::DocumentUpdate),
        )
        .await?;
    Ok(Some(read && update && invoke))
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn claim(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    agent: &identity::Did,
    doc_id: &str,
) -> Result<Option<Intent>> {
    claim_inner(
        node,
        access,
        agent,
        doc_id,
        true,
        #[cfg(any(test, feature = "test-fixtures"))]
        None,
    )
    .await
}

#[cfg(any(test, feature = "test-fixtures"))]
pub struct ClaimPause {
    pub observed: nuclei::sync::Notify,
    pub resume: nuclei::sync::Notify,
    pub armed: std::sync::atomic::AtomicBool,
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn claim_paused(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    agent: &identity::Did,
    doc_id: &str,
    pause: &ClaimPause,
) -> Result<Option<Intent>> {
    claim_inner(node, access, agent, doc_id, true, Some(pause)).await
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn claim_unavailable(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    agent: &identity::Did,
    doc_id: &str,
) -> Result<Option<Intent>> {
    claim_inner(node, access, agent, doc_id, false, None).await
}

async fn claim_inner(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    agent: &identity::Did,
    doc_id: &str,
    allow_new: bool,
    #[cfg(any(test, feature = "test-fixtures"))] pause: Option<&ClaimPause>,
) -> Result<Option<Intent>> {
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(agent.as_str()),
        "tool control claim access differs from its selected agent"
    );
    access.transact_write("tool_control.claim", |txn| {
        Box::pin(async move {
            let response = {
                use gents_protocol::document_query::{
                    fields::{agent_tool_control as control, agent_tool_control_claim as control_claim},
                    Filter, Query, QuerySet, Selection,
                };
                let control_row = Query::select(
                    Selection::doc_id()
                        .field(control::INTENT_ID)
                        .field(control::INTENT_JSON)
                        .field(control::CLIENT_DID)
                        .field(control::AGENT_DID)
                        .field(control::NODE_DID)
                        .field(control::SESSION_ID)
                        .field(control::SESSION_DOC_ID)
                        .field(control::REQUEST_DOC_ID)
                        .field(control::REQUESTER_DID)
                        .field(control::TOOL_CALL_ID)
                        .field(control::TOOL_CALL_DOC_ID)
                        .field(control::ACTION)
                        .field(control::STATE),
                )
                .filter(Filter::eq(control::DOC_ID, doc_id))
                .limit(2);
                let claim_rows = Query::select(
                    Selection::doc_id()
                        .field(control_claim::AGENT_DID)
                        .field(control_claim::INTENT_JSON)
                        .field(control_claim::RECEIPT_JSON),
                )
                .filter(Filter::eq(control_claim::INTENT_DOC_ID, doc_id));
                let query = QuerySet::new()
                    .plain(&control_row)
                    .plain(&claim_rows)
                    .render();
                txn.run(&query).await?
            };
            let intents: Vec<Intent> = serde_json::from_value(response["data"]["AgentToolControl"].clone())?;
            let [intent] = intents.as_slice() else { return Ok(None); };
            if intent.agent_did != agent.as_str() || !matches!(intent.state.as_str(), "pending" | "claimed") {
                return Ok(None);
            }
            let signed: gents_protocol::process_control::ToolControlIntent = match serde_json::from_str(&intent.intent_json) {
                Ok(signed) => signed,
                Err(_) => return Ok(None),
            };
            if !signature_matches(&signed, &intent.client_did) || signed.intent_id != intent.intent_id
                || signed.client_did != intent.client_did || signed.agent_did != intent.agent_did
                || signed.node_did != intent.node_did || signed.session_id != intent.session_id
                || signed.session_doc_id != intent.session_doc_id || signed.request_doc_id != intent.request_doc_id
                || signed.requester_did != intent.requester_did || signed.tool_call_id != intent.tool_call_id
                || signed.tool_call_doc_id != intent.tool_call_doc_id || signed.action != intent.action {
                return Ok(None);
            }
            let owners = txn.document_owners("AgentToolControl", std::slice::from_ref(&intent.doc_id)).await?;
            if owners.len() != 1 || owners[0].owner.as_ref().map(identity::Did::as_str) != Some(intent.client_did.as_str()) {
                return Ok(None);
            }
            let target = {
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
            let rows: Vec<Invocation> = serde_json::from_value(target["data"]["AgentToolCall"].clone())?;
            let [row] = rows.as_slice() else { return Ok(None); };
            if !signed_invocation_authorized(&signed, &intent.client_did, &intent.action, row) {
                return Ok(None);
            }
            let claims = response["data"]["AgentToolControlClaim"].as_array().context("control claim query omitted rows")?;
            let mut own_claim = None;
            for claim in claims {
                if claim["agent_did"].as_str() != Some(agent.as_str()) { continue; }
                let claim_doc = claim["_docID"].as_str().context("control claim lacks document ID")?;
                let owners = txn.document_owners("AgentToolControlClaim", &[claim_doc.to_owned()]).await?;
                if owners.len() == 1 && owners[0].owner.as_ref().map(identity::Did::as_str) == Some(agent.as_str()) {
                    anyhow::ensure!(claim["intent_json"].as_str() == Some(intent.intent_json.as_str()), "claim retained a different signed intent");
                    anyhow::ensure!(own_claim.replace(claim).is_none(), "selected agent has ambiguous control claims");
                }
            }
            let (claim_doc, existing_receipt) = if let Some(claim) = own_claim {
                let claim_doc = claim["_docID"].as_str().context("control claim lacks document ID")?;
                (claim_doc.to_owned(), claim["receipt_json"].as_str().map(str::to_owned))
            } else {
                let Some(session) = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(txn, &intent.node_did, &intent.session_id).await? else { return Ok(None); };
                if session.doc_id != intent.session_doc_id || session.session.agent_did != intent.agent_did { return Ok(None); }
                let Some((agent_doc, agent_row)) = gents_documents::read_desired_state_record_in_txn(txn, gents_store::collection::Collection::Agent, &intent.node_did, &intent.agent_did).await? else { return Ok(None); };
                let Some(lifecycle) = crate::call::lifecycle::ToolCallLifecycle::load_by_doc_id_in_txn(txn, node.clone(), &intent.tool_call_doc_id, &intent.node_did, &intent.session_id, intent.requester_did.as_deref()).await? else { return Ok(None); };
                if lifecycle.actor() != agent || lifecycle.tool_call_id() != intent.tool_call_id { return Ok(None); }
                let authority = client_authority(txn, intent, &agent_doc).await?;
                if authority.is_some() && (authority == Some(false) || !allow_new || agent_row["enabled"].as_bool() == Some(false)) {
                    let signer = txn.managed_agent_signer().context("tool control requires a managed Agent signer")?;
                    let receipt = signed_receipt(intent, gents_protocol::process_control::ToolControlReceiptOutcome::Rejected, &signer).await?;
                    txn.execute_with_variables(
                        "mutation($input: AgentToolControlClaimMutationInputArg!) { create_AgentToolControlClaim(input: $input) { _docID } }",
                        &serde_json::json!({"input": {"_filed_underID": intent.session_doc_id, "intent_doc_id": intent.doc_id, "intent_json": intent.intent_json, "agent_did": agent.as_str(), "receipt_json": receipt, "settled": true}}),
                    ).await?;
                    txn.execute_with_variables(
                        &format!(r#"mutation($input: AgentToolControlMutationInputArg!) {{ update_AgentToolControl(docID: "{}", input: $input) {{ _docID }} }}"#, escape_graphql_string(doc_id)),
                        &serde_json::json!({"input": {"state": "denied", "outcome_json": receipt}}),
                    ).await?;
                    return Ok(None);
                }
                if authority != Some(true) { return Ok(None); }
                #[cfg(any(test, feature = "test-fixtures"))]
                if let Some(pause) = pause {
                    if pause.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        pause.observed.notify_one();
                        pause.resume.notified().await;
                    }
                }
                let created = txn.execute_with_variables(
                    "mutation($input: AgentToolControlClaimMutationInputArg!) { create_AgentToolControlClaim(input: $input) { _docID } }",
                    &serde_json::json!({"input": {"_filed_underID": intent.session_doc_id, "intent_doc_id": intent.doc_id, "intent_json": intent.intent_json, "agent_did": agent.as_str(), "settled": false}}),
                ).await?;
                {
                    use gents_protocol::document_query::{fields::agent_tool_control as fields, Input, Update};
                    let update = Update::doc(doc_id, Input::new().set(fields::STATE, "claimed")).render();
                    txn.run(&update).await?;
                }
                (gents_store::graphql::created_doc_id(&created, "AgentToolControlClaim")?, None)
            };
            Ok(Some(Intent {
                doc_id: intent.doc_id.clone(), intent_id: intent.intent_id.clone(), intent_json: intent.intent_json.clone(), client_did: intent.client_did.clone(),
                agent_did: intent.agent_did.clone(), node_did: intent.node_did.clone(),
                session_id: intent.session_id.clone(), session_doc_id: intent.session_doc_id.clone(),
                request_doc_id: intent.request_doc_id.clone(), requester_did: intent.requester_did.clone(),
                tool_call_id: intent.tool_call_id.clone(), tool_call_doc_id: intent.tool_call_doc_id.clone(),
                action: intent.action.clone(), state: "claimed".into(), claim_doc_id: claim_doc,
                existing_receipt,
            }))
        })
    }).await
}

pub async fn recover_claim(
    access: &ConfigAccess,
    agent: &identity::Did,
    node_did: &str,
    claim_doc_id: &str,
) -> Result<Option<Intent>> {
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(agent.as_str()),
        "claim recovery requires its selected agent"
    );
    access
        .transact_readonly("tool_control.recover_claim", |txn| {
            Box::pin(async move {
                let response = {
                    use gents_protocol::document_query::{
                        fields::agent_tool_control_claim as fields, Filter, Query, Selection,
                    };
                    let query = Query::select(
                        Selection::doc_id()
                            .field(fields::INTENT_DOC_ID)
                            .field(fields::INTENT_JSON)
                            .field(fields::AGENT_DID)
                            .field(fields::RECEIPT_JSON),
                    )
                    .filter(Filter::eq(fields::DOC_ID, claim_doc_id))
                    .limit(2)
                    .render();
                    txn.run(&query).await?
                };
                let rows = response["data"]["AgentToolControlClaim"]
                    .as_array()
                    .context("claim recovery omitted rows")?;
                let [row] = rows.as_slice() else {
                    return Ok(None);
                };
                let owners = txn
                    .document_owners("AgentToolControlClaim", &[claim_doc_id.to_owned()])
                    .await?;
                if owners.len() != 1
                    || owners[0].owner.as_ref().map(identity::Did::as_str) != Some(agent.as_str())
                    || row["agent_did"].as_str() != Some(agent.as_str())
                    || !row["receipt_json"].is_null()
                {
                    return Ok(None);
                }
                let raw = row["intent_json"]
                    .as_str()
                    .context("claim has no retained signed intent")?;
                let signed: gents_protocol::process_control::ToolControlIntent =
                    serde_json::from_str(raw)?;
                if signed.validate_shape().is_err()
                    || signed.agent_did != agent.as_str()
                    || signed.node_did != node_did
                    || !gents_store::identity::verify_did_signature(
                        &signed.client_did,
                        &signed.signing_payload()?,
                        &signed.signature,
                    )
                    .unwrap_or(false)
                {
                    return Ok(None);
                }
                let intent_doc_id = row["intent_doc_id"]
                    .as_str()
                    .context("claim has no intent document")?;
                Ok(Some(Intent {
                    doc_id: intent_doc_id.into(),
                    intent_id: signed.intent_id,
                    intent_json: raw.into(),
                    client_did: signed.client_did,
                    agent_did: signed.agent_did,
                    node_did: signed.node_did,
                    session_id: signed.session_id,
                    session_doc_id: signed.session_doc_id,
                    request_doc_id: signed.request_doc_id,
                    requester_did: signed.requester_did,
                    tool_call_id: signed.tool_call_id,
                    tool_call_doc_id: signed.tool_call_doc_id,
                    action: signed.action,
                    state: "claimed".into(),
                    claim_doc_id: claim_doc_id.into(),
                    existing_receipt: None,
                }))
            })
        })
        .await
}

/// The physical invocation and action of a claimed, signature-verified control.
pub struct ClaimedTarget<'a> {
    pub node_did: &'a str,
    pub session_id: &'a str,
    pub requester_did: Option<&'a str>,
    pub tool_call_id: &'a str,
    pub tool_call_doc_id: &'a str,
    pub action: &'a str,
}

/// Applies a claimed control as its selected Agent through the existing process
/// or job owner. The invocation is reloaded as that Agent, so native ACP decides
/// visibility, and the terminal write races the call's own completion there.
pub async fn apply_claimed(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    executions: &crate::call::hook::background_executions::BackgroundExecutionRegistry,
    agent: &identity::Did,
    target: ClaimedTarget<'_>,
) -> Result<gents_protocol::process_control::ToolControlReceiptOutcome> {
    use crate::call::lifecycle::{ToolCallLifecycle, ToolRowKind};
    use gents_protocol::process_control::ToolControlReceiptOutcome;
    use gents_protocol::tool_call::AwaitMode;
    let signer = access
        .managed_agent_signer()
        .context("tool control requires a managed Agent signer")?;
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(agent.as_str()) && signer.did() == agent.as_str(),
        "tool control actor mismatch"
    );
    let mut lifecycle = ToolCallLifecycle::load_by_doc_id_as(
        node.clone(),
        agent.clone(),
        target.tool_call_doc_id,
        target.node_did,
        target.session_id,
        target.requester_did,
    )
    .await?
    .context("claimed invocation is unavailable to its selected agent")?;
    lifecycle.bind_agent_signer(Some(signer))?;
    anyhow::ensure!(
        lifecycle.actor() == agent && lifecycle.tool_call_id() == target.tool_call_id,
        "claimed invocation has a different execution owner"
    );
    Ok(match target.action {
        "process_stop"
            if lifecycle.kind() == ToolRowKind::Native
                && lifecycle.await_mode() == AwaitMode::Background =>
        {
            ToolControlReceiptOutcome::Process(
                super::cancel_loaded_background_tool_call(
                    node.clone(),
                    executions,
                    // A native process row never settles a session message.
                    &gents_session::session::message::NoSessionMessageGoals,
                    lifecycle,
                    "explicit_cancel",
                )
                .await?,
            )
        }
        "job_stop" | "job_pause" if lifecycle.kind() == ToolRowKind::PluginJob => {
            let action = if target.action == "job_stop" {
                gents_protocol::job::JobControlKind::Stop
            } else {
                gents_protocol::job::JobControlKind::Pause
            };
            let scope = gents_session::tool_control::background_status::ProcessControlScope {
                request_id: String::new(),
                session_id: target.session_id.to_owned(),
                node_did: target.node_did.to_owned(),
                requester_did: target.requester_did.map(str::to_owned),
            };
            ToolControlReceiptOutcome::Job(
                crate::background::job::control::control_lifecycle(
                    access, &scope, lifecycle, action,
                )
                .await?,
            )
        }
        _ => ToolControlReceiptOutcome::Rejected,
    })
}

pub async fn execute_claimed(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    executions: &crate::call::hook::background_executions::BackgroundExecutionRegistry,
    agent: &identity::Did,
    intent: Intent,
) -> Result<()> {
    use gents_protocol::process_control::ToolControlReceiptOutcome;
    let signer = access
        .managed_agent_signer()
        .context("tool control requires a managed Agent signer")?;
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(agent.as_str()) && signer.did() == agent.as_str(),
        "tool control actor mismatch"
    );
    let receipt = if let Some(receipt) = intent.existing_receipt.as_ref() {
        receipt.clone()
    } else {
        let attempted = apply_claimed(
            node,
            access,
            executions,
            agent,
            ClaimedTarget {
                node_did: &intent.node_did,
                session_id: &intent.session_id,
                requester_did: intent.requester_did.as_deref(),
                tool_call_id: &intent.tool_call_id,
                tool_call_doc_id: &intent.tool_call_doc_id,
                action: &intent.action,
            },
        )
        .await;
        let outcome = match attempted {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::warn!(tool_control_doc_id = %intent.doc_id, %error, "tool control outcome could not be confirmed");
                ToolControlReceiptOutcome::Unconfirmed
            }
        };
        let signed = signed_receipt(&intent, outcome, &signer).await?;
        access.transact_write("tool_control.receipt", |txn| {
            let signed = &signed;
            let intent = &intent;
            Box::pin(async move {
                let response = {
                    use gents_protocol::document_query::{fields::agent_tool_control_claim as fields, Filter, Query, Selection};
                    let query = Query::select(Selection::doc_id().field(fields::RECEIPT_JSON))
                        .filter(Filter::eq(fields::DOC_ID, &intent.claim_doc_id))
                        .filter(Filter::eq(fields::INTENT_DOC_ID, &intent.doc_id))
                        .filter(Filter::eq(fields::AGENT_DID, agent.as_str()))
                        .limit(2)
                        .render();
                    txn.run(&query).await?
                };
                let rows = response["data"]["AgentToolControlClaim"].as_array().context("receipt claim query omitted rows")?;
                let [row] = rows.as_slice() else { anyhow::bail!("receipt claim is unavailable"); };
                let owners = txn.document_owners("AgentToolControlClaim", std::slice::from_ref(&intent.claim_doc_id)).await?;
                anyhow::ensure!(owners.len() == 1 && owners[0].owner.as_ref().map(identity::Did::as_str) == Some(agent.as_str()), "receipt claim has a different native owner");
                if let Some(existing) = row["receipt_json"].as_str() { return Ok(existing.to_owned()); }
                txn.execute_with_variables(
                    &format!(r#"mutation($input: AgentToolControlClaimMutationInputArg!) {{ update_AgentToolControlClaim(docID: "{}", input: $input) {{ _docID }} }}"#, escape_graphql_string(&intent.claim_doc_id)),
                    &serde_json::json!({"input": {"receipt_json": signed, "settled": true}}),
                ).await?;
                Ok::<_, anyhow::Error>(signed.clone())
            })
        }).await?
    };
    access.transact_write("tool_control.publish_receipt", |txn| {
        let receipt = &receipt;
        let intent = &intent;
        Box::pin(async move {
            let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(txn, &intent.node_did, &intent.session_id).await?.context("receipt session is unavailable")?;
            anyhow::ensure!(session.doc_id == intent.session_doc_id && session.session.agent_did == intent.agent_did, "receipt session scope changed");
            let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(txn, gents_store::collection::Collection::Agent, &intent.node_did, &intent.agent_did).await?.context("receipt agent is unavailable")?;
            anyhow::ensure!(client_authority(txn, intent, &agent_doc).await? == Some(true), "receipt publication is not authorized");
            let response = txn.execute_with_variables(
                &format!(r#"mutation($input: AgentToolControlMutationInputArg!) {{ update_AgentToolControl(docID: "{}", input: $input) {{ _docID }} }}"#, escape_graphql_string(&intent.doc_id)),
                &serde_json::json!({"input": {"state": "done", "outcome_json": receipt}}),
            ).await?;
            anyhow::ensure!(response["data"]["update_AgentToolControl"].as_array().is_some_and(|rows| rows.len() == 1), "receipt mirror was not published");
            Ok::<_, anyhow::Error>(())
        })
    }).await?;
    Ok(())
}

/// The runtime sweeps with each active selected agent. Claimed work remains
/// durable until its existing process or job owner confirms an outcome.
pub async fn run(
    node: Arc<EmbeddedNode>,
    node_did: String,
    executions: crate::call::hook::background_executions::BackgroundExecutionRegistry,
    mut agents: Box<dyn AgentIdentityWatch>,
    sweep_interval: std::time::Duration,
    cancel: nuclei::sync::CancellationToken,
) -> Result<()> {
    let mut changes =
        gents_store::subscription_source::subscribe_collections(&node, ["AgentToolControl"])?;
    let mut interval = nuclei::time::interval(sweep_interval);
    interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    let mut failed = rapidhash::RapidHashSet::default();
    loop {
        let (identities, active) = agents.watched_and_active_agents()?;
        for selected in identities {
            let agent = identity::Did::new(selected.did())?;
            let access = match ConfigAccess::local_managed_agent(
                node.clone(),
                agent.clone(),
                selected.as_ref(),
            ) {
                Ok(access) => access,
                Err(error) => {
                    tracing::warn!(agent_did = %agent, %error, "tool control signer unavailable");
                    continue;
                }
            };
            let claims_query = {
                use gents_protocol::document_query::{
                    fields::agent_tool_control_claim as fields, Filter, Query, Selection,
                };
                Query::select(Selection::doc_id())
                    .filter(Filter::eq(fields::AGENT_DID, agent.as_str()))
                    .filter(Filter::eq(fields::SETTLED, false))
                    .render()
            };
            match access.read(&claims_query).await {
                Ok(result) => {
                    // An Agent without the baseline (a disabled one is still
                    // watched) cannot read its claims; that Agent's sweep is
                    // unavailable, not the runtime's.
                    let Some(claims) = result["data"]["AgentToolControlClaim"].as_array() else {
                        tracing::warn!(agent_did = %agent, "tool control claim sweep omitted rows");
                        continue;
                    };
                    for id in claims.iter().filter_map(|row| row["_docID"].as_str()) {
                        if failed.contains(id) {
                            continue;
                        }
                        match recover_claim(&access, &agent, &node_did, id).await {
                            Ok(Some(intent)) => {
                                if let Err(error) =
                                    execute_claimed(&node, &access, &executions, &agent, intent)
                                        .await
                                {
                                    tracing::warn!(claim_doc_id = id, %error, "retained tool control could not complete");
                                    failed.insert(id.to_owned());
                                }
                            }
                            Ok(None) => {}
                            Err(error) => {
                                tracing::warn!(claim_doc_id = id, %error, "tool control claim recovery failed");
                                failed.insert(id.to_owned());
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(agent_did = %agent, %error, "tool control claim sweep failed")
                }
            }
            let query = {
                use gents_protocol::document_query::{
                    fields::agent_tool_control as fields, Filter, Query, Selection,
                };
                Query::select(Selection::doc_id())
                    .filter(Filter::eq(fields::NODE_DID, &node_did))
                    .filter(Filter::eq(fields::AGENT_DID, agent.as_str()))
                    .filter(Filter::any_of(fields::STATE, ["pending", "claimed"]))
                    .render()
            };
            let result = match access.read(&query).await {
                Ok(result) => result,
                Err(error) => {
                    tracing::warn!(%error, "tool control sweep failed");
                    continue;
                }
            };
            let Some(rows) = result["data"]["AgentToolControl"].as_array() else {
                tracing::warn!(agent_did = %agent, "tool control sweep omitted rows");
                continue;
            };
            for id in rows.iter().filter_map(|row| row["_docID"].as_str()) {
                if failed.contains(id) {
                    continue;
                }
                match claim_inner(
                    &node,
                    &access,
                    &agent,
                    id,
                    active.contains(agent.as_str()),
                    #[cfg(any(test, feature = "test-fixtures"))]
                    None,
                )
                .await
                {
                    Ok(Some(intent)) => {
                        if let Err(error) =
                            execute_claimed(&node, &access, &executions, &agent, intent).await
                        {
                            tracing::warn!(tool_control_doc_id = id, %error, "claimed tool control could not complete");
                            failed.insert(id.to_owned());
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(tool_control_doc_id = id, %error, "tool control could not be claimed");
                        failed.insert(id.to_owned());
                    }
                }
            }
        }
        nuclei::select! {
            _ = cancel.cancelled() => return Ok(()),
            _ = interval.tick() => { failed.clear(); },
            changed = changes.recv() => { if changed.is_none() { return Err(anyhow::anyhow!("tool control change subscription closed")); } },
            changed = agents.changed() => { if changed.is_err() { return Err(anyhow::anyhow!("active agent snapshot closed")); } },
        }
    }
}
