use gents_protocol::goal_control::{SessionGoalControl, SessionGoalControlReceipt};
use gents_protocol::request_input::AttachmentFile;

use super::*;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;

mod provenance;
#[cfg(test)]
mod tests;
pub use provenance::{
    load_applied_opening_goal_id, load_applied_opening_goal_ids,
    load_applied_opening_goal_provenance, OpeningGoalProvenance,
};

/// Preparation has no database effect. A caller retaining this command must
/// commit it to its existing encrypted journal before publication is allowed.
pub async fn prepare_session_goal_control(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    mut command: SessionGoalControl,
) -> Result<SessionGoalControl> {
    anyhow::ensure!(
        command.requester_did == signer.did()
            && access.actor_did().as_deref() == Some(signer.did()),
        "goal control signer differs from its author"
    );
    command.native_evidence = if let Some(request) = command.initial_request.as_deref() {
        anyhow::ensure!(
            matches!(
                &command.operation,
                gents_protocol::goal_control::GoalOperation::Create { .. }
            ) && request.admission.signer_did == command.requester_did
                && request.session_doc_id == command.session_doc_id
                && request.agent_did == command.agent_did
                && request.agent_doc_id.as_deref() == Some(command.agent_doc_id.as_str()),
            "goal request differs from its signed command scope"
        );
        let input = gents_store::config_client::client_request_input(request)?;
        let create = request;
        let ids = access.home_policy_ids().await?;
        let request =
            gents_store::config_client::prepare_request_evidence(signer, input, ids).await?;
        let request_credentials = access
            .stored_create_credentials(signer, create, &request)
            .await?;
        let replacement_delete = match command.expected.as_ref() {
            Some(revision) => Some(
                gents_store::config_client::prepare_goal_delete_evidence(
                    access,
                    signer,
                    &revision.document,
                )
                .await?,
            ),
            None => None,
        };
        Some(gents_protocol::goal_control::GoalNativeEvidence {
            request,
            replacement_delete,
            request_credentials,
        })
    } else {
        None
    };
    command.signature = signer.sign(&command.signing_payload()?).await?;
    command.validate_shape()?;
    Ok(command)
}

async fn validate_prepared(signer: &dyn NodeIdentity, command: &SessionGoalControl) -> Result<()> {
    command.validate_shape()?;
    anyhow::ensure!(
        command.requester_did == signer.did()
            && signer
                .verify(
                    &command.requester_did,
                    &command.signing_payload()?,
                    &command.signature,
                )
                .await?,
        "retained goal command does not match its authenticated author"
    );
    Ok(())
}

async fn retained_control(
    access: &ConfigAccess,
    command: &SessionGoalControl,
) -> Result<Option<serde_json::Value>> {
    use gents_protocol::document_query::{
        fields::agent_session_goal_control as fields, filed_under_session, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::doc_id()
            .field(fields::COMMAND_ID)
            .field(fields::REQUESTER_DID)
            .field(fields::REQUESTER_PEER_ID)
            .field(fields::NODE_DID)
            .field(fields::AGENT_DID)
            .field(fields::SESSION_ID)
            .field(fields::SESSION_DOC_ID)
            .field(fields::INTENT_JSON),
    )
    .filter(filed_under_session(&command.node_did, &command.session_id))
    .filter(Filter::eq(fields::COMMAND_ID, &command.command_id))
    .limit(2)
    .render();
    let response = access.read(&query).await?;
    let rows = response["data"]["AgentSessionGoalControl"]
        .as_array()
        .context("goal command observation omitted its records")?;
    anyhow::ensure!(rows.len() <= 1, "goal command identity is ambiguous");
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let stored: SessionGoalControl = serde_json::from_str(
        row["intent_json"]
            .as_str()
            .context("retained goal command is unavailable")?,
    )?;
    anyhow::ensure!(
        stored.computed_digest()? == command.computed_digest()?
            && row["command_id"] == command.command_id
            && row["requester_did"] == command.requester_did
            && row["node_did"] == command.node_did
            && row["agent_did"] == command.agent_did
            && row["session_id"] == command.session_id
            && row["session_doc_id"] == serde_json::to_value(&command.session_doc_id)?
            && row["requester_peer_id"] == serde_json::to_value(&command.requester_peer_id)?,
        "goal command identity is bound to different signed input"
    );
    Ok(Some(row.clone()))
}

/// Whether the home holds the acting client's Goal command of this identity,
/// filed under `(node_did, session_id)` and owned by the acting client,
/// answered or not.
pub async fn holds_session_goal_control(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    command_id: &str,
) -> Result<bool> {
    use gents_protocol::document_query::{
        fields::agent_session_goal_control as fields, filed_under_session, Filter, Query, Selection,
    };
    let actor = access
        .actor_did()
        .context("goal command observation requires its client")?;
    let query = Query::select(Selection::<fields::Doc>::doc_id())
        .filter(filed_under_session(node_did, session_id))
        .filter(Filter::eq(fields::COMMAND_ID, command_id))
        .filter(Filter::eq(fields::REQUESTER_DID, actor))
        .limit(2)
        .render();
    let response = access
        .transact_readonly("goal.holds_session_control", |txn| {
            let query = &query;
            Box::pin(async move {
                let mut response = txn.run(query).await?;
                txn.retain_rows_owned_by_actor(&mut response, "AgentSessionGoalControl")
                    .await?;
                Ok::<_, gents_store::config_client::ConfigClientError>(response)
            })
        })
        .await?;
    let rows = response["data"]["AgentSessionGoalControl"]
        .as_array()
        .context("goal command observation omitted its records")?;
    Ok(!rows.is_empty())
}

async fn verified_receipt(
    row: &serde_json::Value,
    signer: &dyn NodeIdentity,
    command: &SessionGoalControl,
) -> Result<Option<SessionGoalControlReceipt>> {
    let receipt = row["receipt_json"]
        .as_str()
        .and_then(|raw| serde_json::from_str::<SessionGoalControlReceipt>(raw).ok());
    if let Some(receipt) = receipt {
        if receipt.validate_for(command).is_ok()
            && signer
                .verify(
                    &command.agent_did,
                    &receipt.signing_payload()?,
                    &receipt.signature,
                )
                .await
                .unwrap_or(false)
        {
            return Ok(Some(receipt));
        }
    }
    Ok(None)
}

async fn receipt_row(
    access: &ConfigAccess,
    command_doc_id: &str,
) -> Result<Option<serde_json::Value>> {
    use gents_protocol::document_query::{
        fields::agent_session_goal_receipt as fields, Filter, Query, Selection,
    };
    let query = Query::select(Selection::new().field(fields::RECEIPT_JSON))
        .filter(Filter::eq(fields::CONTROL_ID, command_doc_id))
        .limit(2)
        .render();
    let response = access.read(&query).await?;
    let rows = response["data"]["AgentSessionGoalReceipt"]
        .as_array()
        .context("goal receipt observation omitted its records")?;
    anyhow::ensure!(rows.len() <= 1, "goal receipt identity is ambiguous");
    Ok(rows.first().cloned())
}

/// Missing or unverified receipts remain unconfirmed. This read never creates
/// a command, refreshes its signature, or infers application from current Goal state.
pub async fn recover_session_goal_control(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    command: &SessionGoalControl,
) -> Result<Option<SessionGoalControlReceipt>> {
    validate_prepared(signer, command).await?;
    match retained_control(access, command).await? {
        Some(row) => match receipt_row(access, &document_id(&row)?).await? {
            Some(receipt) => verified_receipt(&receipt, signer, command).await,
            None => Ok(None),
        },
        None => Ok(None),
    }
}

/// Resumption publishes only the exact retained signature and first request.
/// A committed command is reused even after its issuance window has elapsed;
/// the runtime's existing receipt and authority owners decide its outcome.
pub async fn submit_prepared_session_goal_control(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    command: &SessionGoalControl,
    files: &[AttachmentFile],
) -> Result<SessionGoalControlReceipt> {
    validate_prepared(signer, command).await?;
    let document = if let Some(row) = retained_control(access, command).await? {
        document_id(&row)?
    } else {
        match publish(access, command, files).await {
            Ok(document) => document,
            Err(error) => match retained_control(access, command).await? {
                Some(row) => document_id(&row)?,
                None => return Err(error),
            },
        }
    };
    if let ConfigAccess::Graphql(endpoint) = access {
        if endpoint.requires_client_delegation().await? {
            let mut url = url::Url::parse(endpoint.url())?;
            let base = url
                .path()
                .strip_suffix("/api/v0/graphql")
                .context("runtime endpoint has no GraphQL path")?;
            url.set_path(&format!(
                "{base}{}",
                gents_protocol::goal_control::APPLY_GOAL_CONTROL_PATH
            ));
            let client = endpoint.no_redirect_http_client().await?;
            let apply = gents_protocol::goal_control::ApplyGoalControl {
                node_did: command.node_did.clone(),
                command_doc_id: document.clone(),
                agent_did: command.agent_did.clone(),
            };
            endpoint
                .send_resolving(|endpoint| {
                    Ok(endpoint.authorize(client.post(url.clone()))?.json(&apply))
                })
                .await??
                .error_for_status()?;
        }
    }
    // The runtime leaves a creation without native request evidence unanswered;
    // every other control is answered after it rechecks the requester's access
    // in the effect transaction.
    if matches!(
        command.operation,
        gents_protocol::goal_control::GoalOperation::Create { .. }
    ) && command.native_evidence.is_none()
    {
        if let Some(row) = receipt_row(access, &document).await? {
            if let Some(receipt) = verified_receipt(&row, signer, command).await? {
                return Ok(receipt);
            }
        }
        anyhow::bail!("Goal creation was saved but remains pending: it lacks the requester's native request evidence that the runtime needs to create the Goal.");
    }
    let query = {
        use gents_protocol::document_query::{
            fields::agent_session_goal_receipt as fields, Filter, Query, Selection,
        };
        Query::select(Selection::new().field(fields::RECEIPT_JSON))
            .filter(Filter::eq(fields::CONTROL_ID, &document))
            .render()
    };
    enum ReceiptWait {
        Graphql(gents_store::config_client::GraphqlSubscription),
        #[cfg(feature = "embedded-node")]
        Local(gents_store::subscription_source::ChangeSubscription),
    }
    let answered = async {
        let mut wait = match access {
            ConfigAccess::Graphql(_) => {
                let escaped_doc = escape_graphql_string(&document);
                ReceiptWait::Graphql(
                    access
                        .subscribe(&format!(
                            r#"subscription {{ AgentSessionGoalReceipt(filter: {{ command_doc_id: {{ _eq: "{escaped_doc}" }} }}) {{ _docID }} }}"#
                        ))
                        .await?,
                )
            }
            #[cfg(feature = "embedded-node")]
            ConfigAccess::Local(_) => {
                let node = access
                    .local_node()
                    .context("local goal receipt observation requires node")?;
                ReceiptWait::Local(gents_store::subscription_source::subscribe_collections(
                    node.as_ref(),
                    ["AgentSessionGoalReceipt"],
                )?)
            }
        };
        loop {
            let response = access.read(&query).await?;
            let rows = response["data"]["AgentSessionGoalReceipt"]
                .as_array()
                .context("goal receipt observation omitted its records")?;
            anyhow::ensure!(rows.len() <= 1, "goal receipt identity is ambiguous");
            if let Some(row) = rows.first() {
                if let Some(receipt) = verified_receipt(row, signer, command).await? {
                    return Ok::<_, anyhow::Error>(receipt);
                }
            }
            match &mut wait {
                ReceiptWait::Graphql(subscription) => {
                    if subscription.recv().await?.is_none() {
                        if subscription.end()
                            == Some(gents_store::config_client::SubscriptionEnd::RenewalDue)
                        {
                            let escaped_doc = escape_graphql_string(&document);
                            *subscription = access
                                .subscribe(&format!(
                                    r#"subscription {{ AgentSessionGoalReceipt(filter: {{ command_doc_id: {{ _eq: "{escaped_doc}" }} }}) {{ _docID }} }}"#
                                ))
                                .await?;
                            continue;
                        }
                        anyhow::bail!(
                            "goal receipt subscription closed before an agent receipt arrived"
                        );
                    }
                }
                #[cfg(feature = "embedded-node")]
                ReceiptWait::Local(subscription) => {
                    if subscription.recv().await.is_none() {
                        anyhow::bail!(
                            "goal receipt subscription closed before an agent receipt arrived"
                        );
                    }
                }
            }
        }
    };
    nuclei::time::timeout(std::time::Duration::from_secs(30), answered).await
        .with_context(|| format!("Goal control {} was saved and is waiting for the runtime; its outcome is not yet confirmed.", command.command_id))?
}

/// The command's author links it to its session and Agent in one transaction
/// (`Background.ProcessControl.ClientIntent`): outside a transaction a native
/// relationship change also requires `get-collection`, which a collaborating
/// User need not hold. Recovery must not require a second grant.
async fn stage_command_relationships(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    command: &SessionGoalControl,
    document: &str,
) -> Result<()> {
    let session = command
        .session_doc_id
        .as_deref()
        .context("goal command has no session document")?;
    txn.add_resource_relationship(
        "AgentSessionGoalControl",
        document,
        "parent",
        "sessions",
        session,
    )
    .await?;
    txn.add_actor_relationship(
        "AgentSessionGoalControl",
        document,
        "working_agent",
        &::identity::Did::new(&command.agent_did)?,
    )
    .await?;
    Ok(())
}

fn document_id(row: &serde_json::Value) -> Result<String> {
    row["_docID"]
        .as_str()
        .map(str::to_owned)
        .context("retained goal command has no document identity")
}

pub(super) async fn publish(
    access: &ConfigAccess,
    command: &SessionGoalControl,
    files: &[AttachmentFile],
) -> Result<String> {
    let session = command
        .session_doc_id
        .as_deref()
        .context("goal command has no session document")?;
    let input = serde_json::json!({
        "command_id": command.command_id,
        "requester_did": command.requester_did,
        "requester_peer_id": command.requester_peer_id,
        "node_did": command.node_did,
        "agent_did": command.agent_did,
        "session_id": command.session_id,
        "_filed_underID": session,
        "session_doc_id": session,
        "intent_json": serde_json::to_string(command)?,
    });
    let references = command
        .initial_request
        .as_ref()
        .map_or(&[][..], |create| create.input.attachments.as_slice());
    let response = access.transact_signed_conflict_rebuild("goal.submit_session_control", |txn| {
        let input = input.clone();
        Box::pin(async move {
            gents_session::session::attachments::stage_attachments_in_txn(
                txn, session, references, files,
            )
            .await?;
            let response = txn.execute_client_signed_create(
                "mutation($input: AgentSessionGoalControlMutationInputArg!) { create_AgentSessionGoalControl(input: $input) { _docID } }",
                &serde_json::json!({"input": input}),
                gents_protocol::schemas::AGENT_SESSION_GOAL_CONTROL,
            ).await?;
            let document = gents_store::graphql::created_doc_id(&response, "AgentSessionGoalControl")?;
            stage_command_relationships(txn, command, &document).await?;
            Ok::<_, anyhow::Error>(document)
        })
    }).await?;
    Ok(response)
}
