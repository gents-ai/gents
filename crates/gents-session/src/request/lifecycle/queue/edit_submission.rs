use super::*;
use crate::session::client_requester_scope;
use gents_protocol::request_admission::AgentRequestAdmissionRecord;
use gents_protocol::request_input::{AttachmentFile, RequestAttachment};
use gents_protocol::schemas::{AGENT_REQUEST_NAME, AGENT_SESSION_INPUT_EDIT_NAME};
use gents_protocol::session_input_edit::{
    PendingQueueEdit, SessionInputEdit, SessionInputEditOutcome, SessionInputEditReceipt,
    SESSION_INPUT_EDIT_VERSION,
};
use gents_store::config_client::{ConfigAccess, ConfigClientError, GraphqlSubscription};
use gents_store::identity::NodeIdentity;
#[cfg(feature = "embedded-node")]
use gents_store::subscription_source::{subscribe_collections, ChangeSubscription};

const COMMAND_LIFETIME: chrono::Duration = chrono::Duration::minutes(5);
const RECEIPT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
const RECEIPT_POLL: std::time::Duration = std::time::Duration::from_millis(250);
const SUBSCRIBED_RECEIPT_FALLBACK: std::time::Duration = std::time::Duration::from_secs(5);

pub async fn submit_pending_user_edit(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    admission: AgentRequestAdmissionRecord,
    node_did: &str,
    session_id: &str,
    edit: PendingQueueEdit<RequestAttachment>,
) -> Result<SessionInputEditReceipt> {
    let (edit, files) = edit.freeze()?;
    let requester_did = client_requester_scope(access, node_did, session_id, signer.did()).await?;
    let replacements = super::prepare_pending_user_edit(
        access,
        signer,
        admission,
        node_did,
        session_id,
        &requester_did,
        &edit,
    )
    .await?;
    submit_prepared_edit(
        access,
        signer,
        node_did,
        session_id,
        edit,
        replacements,
        &files,
        None,
    )
    .await
}

/// The queued message a steer delivers first, and the request id its
/// replacement takes when the caller chose one.
pub struct SteeredMessage<'a> {
    pub expected_turn_doc_id: Option<&'a str>,
    pub request_doc_id: &'a str,
    pub request_id: Option<&'a str>,
}

pub async fn submit_pending_user_steer(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    admission: AgentRequestAdmissionRecord,
    node_did: &str,
    session_id: &str,
    edit: PendingQueueEdit<RequestAttachment>,
    steered: SteeredMessage<'_>,
) -> Result<SessionInputEditReceipt> {
    let (edit, files) = edit.freeze()?;
    let SteeredMessage {
        expected_turn_doc_id,
        request_doc_id,
        request_id,
    } = steered;
    anyhow::ensure!(
        edit.messages
            .first()
            .is_some_and(|message| message.request_doc_id == request_doc_id),
        "The steered message must lead its selected queue group."
    );
    let deliveries = edit
        .messages
        .iter()
        .map(|message| {
            if message.request_doc_id == request_doc_id {
                gents_protocol::request_input::QueueDelivery::Steer
            } else {
                gents_protocol::request_input::QueueDelivery::Queue
            }
        })
        .collect::<Vec<_>>();
    let requester_did = client_requester_scope(access, node_did, session_id, signer.did()).await?;
    let replacements = super::management::prepare_pending_user_edit_with_deliveries(
        access,
        signer,
        admission,
        super::management::PendingEditActor {
            node_did,
            session_id,
            requester_did: &requester_did,
        },
        &edit,
        Some(&deliveries),
        request_id,
    )
    .await?;
    submit_prepared_edit(
        access,
        signer,
        node_did,
        session_id,
        edit,
        replacements,
        &files,
        expected_turn_doc_id,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn submit_prepared_edit(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    node_did: &str,
    session_id: &str,
    edit: PendingQueueEdit,
    replacements: Vec<gents_protocol::request_admission::AgentRequestCreate>,
    files: &[AttachmentFile],
    expected_turn_doc_id: Option<&str>,
) -> Result<SessionInputEditReceipt> {
    let requester_did = signer.did();
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(requester_did),
        "edit actor differs from signer"
    );
    let (session_doc_id, agent_did, agent_doc_id) = access
        .transact_readonly("queue.edit.targets", |txn| {
            Box::pin(async move {
                let session =
                    gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                        txn, node_did, session_id,
                    )
                    .await?
                    .context("edit session unavailable")?;
                let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Agent,
                    node_did,
                    &session.session.agent_did,
                )
                .await?
                .context("edit Agent unavailable")?;
                Ok::<_, anyhow::Error>((session.doc_id, session.session.agent_did, agent_doc))
            })
        })
        .await?;
    let ids = access.home_policy_ids().await?;
    let mut replacement_evidence = Vec::with_capacity(replacements.len());
    let mut replacement_credentials = Vec::with_capacity(replacements.len());
    for create in &replacements {
        anyhow::ensure!(
            create.session_doc_id.as_deref() == Some(session_doc_id.as_str())
                && create.agent_doc_id.as_deref() == Some(agent_doc_id.as_str())
                && create.agent_did == agent_did
                && create.admission.signer_did == requester_did,
            "replacement physical targets or signer changed"
        );
        let evidence = gents_store::config_client::prepare_request_evidence(
            signer,
            gents_store::config_client::client_request_input(create)?,
            ids,
        )
        .await?;
        replacement_credentials.push(
            access
                .stored_create_credentials(signer, create, &evidence)
                .await?,
        );
        replacement_evidence.push(evidence);
    }
    let now = access.home_now().await;
    let mut command = SessionInputEdit {
        expected_turn_doc_id: expected_turn_doc_id.map(str::to_owned),
        version: SESSION_INPUT_EDIT_VERSION,
        command_id: uuid::Uuid::new_v4().to_string(),
        requester_did: requester_did.to_owned(),
        requester_peer_id: None,
        node_did: node_did.to_owned(),
        session_id: session_id.to_owned(),
        session_doc_id,
        agent_did,
        agent_doc_id,
        issued_at: now.to_rfc3339(),
        expires_at: (now + COMMAND_LIFETIME).to_rfc3339(),
        edit,
        replacements,
        replacement_evidence,
        replacement_credentials,
        signature: Vec::new(),
    };
    command.signature = signer.sign(&command.signing_payload()).await?;
    command.validate_shape()?;
    let doc_id = publish_edit_command(access, &command, files).await?;
    match nuclei::time::timeout(RECEIPT_WAIT, answered(access, &doc_id, &command)).await {
        Ok(receipt) => receipt,
        Err(_) => anyhow::bail!(
            "Pending edit {} was saved and is waiting for the runtime; its outcome is not yet confirmed.",
            command.command_id
        ),
    }
}

/// Publish the exact signed edit, its native session and Agent relationships
/// and the files its replacements name atomically.
pub async fn publish_edit_command(
    access: &ConfigAccess,
    command: &SessionInputEdit,
    files: &[AttachmentFile],
) -> Result<String> {
    command.validate_shape()?;
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(command.requester_did.as_str()),
        "edit actor differs from author"
    );
    let input = serde_json::json!({"_filed_underID":command.session_doc_id, "command_id":command.command_id, "requester_did":command.requester_did,
        "requester_peer_id":command.requester_peer_id, "node_did":command.node_did,
        "session_id":command.session_id, "intent_json":serde_json::to_string(&command)?});
    let references = command
        .replacements
        .iter()
        .flat_map(|create| create.input.attachments.iter().cloned())
        .collect::<Vec<_>>();
    access.transact_signed_conflict_rebuild_with_finality("queue.submit_pending_edit", |txn| {
        let input = &input;
        let command = &command;
        let references = &references;
        Box::pin(async move {
            crate::session::attachments::stage_attachments_in_txn(
                txn,
                &command.session_doc_id,
                references,
                files,
            )
            .await?;
            let response = txn.execute_client_signed_create(
                "mutation($input: AgentSessionInputEditMutationInputArg!) { create_AgentSessionInputEdit(input: $input) { _docID } }",
                &serde_json::json!({"input":input}), gents_protocol::schemas::AGENT_SESSION_INPUT_EDIT,
            ).await?;
            let doc = gents_store::graphql::created_doc_id(&response, "AgentSessionInputEdit")?;
            txn.add_resource_relationship("AgentSessionInputEdit", &doc, "parent", "sessions", &command.session_doc_id).await?;
            txn.add_actor_relationship("AgentSessionInputEdit", &doc, "working_agent", &identity::Did::new(&command.agent_did)?).await?;
            Ok::<_, anyhow::Error>(doc)
        })
    }).await.map_err(|failure| {
        if failure.unconfirmed {
            failure.error.context(format!("Pending edit {} may have been saved; inspect it before resending", command.command_id))
        } else { failure.error }
    })
}

struct AnsweredWake<'a> {
    access: &'a ConfigAccess,
    doc_id: &'a str,
    node_did: &'a str,
    session_id: &'a str,
    #[cfg(feature = "embedded-node")]
    local_sub: Option<ChangeSubscription>,
    edit_sub: Option<GraphqlSubscription>,
    request_sub: Option<GraphqlSubscription>,
    unsupported: bool,
}

impl<'a> AnsweredWake<'a> {
    fn new(access: &'a ConfigAccess, doc_id: &'a str, command: &'a SessionInputEdit) -> Self {
        Self {
            access,
            doc_id,
            node_did: &command.node_did,
            session_id: &command.session_id,
            #[cfg(feature = "embedded-node")]
            local_sub: None,
            edit_sub: None,
            request_sub: None,
            unsupported: false,
        }
    }

    async fn arm_for_receipt(&mut self) {
        if self.unsupported {
            return;
        }
        #[cfg(feature = "embedded-node")]
        if let Some(node) = self.access.local_node() {
            if self.local_sub.is_none() {
                match subscribe_collections(
                    node,
                    [AGENT_SESSION_INPUT_EDIT_NAME, AGENT_REQUEST_NAME],
                ) {
                    Ok(sub) => self.local_sub = Some(sub),
                    Err(error) => {
                        tracing::warn!(doc_id = %self.doc_id, %error, "edit receipt wait falling back to polling");
                        self.unsupported = true;
                    }
                }
            }
            return;
        }
        if self.edit_sub.is_none() {
            let escaped_doc = escape_graphql_string(self.doc_id);
            let query = format!(
                r#"subscription {{ AgentSessionInputEdit(filter: {{ _docID: {{ _eq: "{escaped_doc}" }} }}) {{ _docID }} }}"#
            );
            match self.access.subscribe(&query).await {
                Ok(sub) => self.edit_sub = Some(sub),
                Err(
                    ConfigClientError::RemoteSubscriptionRequired
                    | ConfigClientError::BearerRequired,
                ) => self.unsupported = true,
                Err(error) => {
                    tracing::warn!(doc_id = %self.doc_id, %error, "edit receipt subscription unavailable; falling back to polling");
                }
            }
        }
    }

    /// Returns `true` if a new `AgentRequest` remote stream was just armed and
    /// the caller should re-check `effect_visible` before sleeping.
    async fn arm_for_effect(&mut self) -> bool {
        #[cfg(feature = "embedded-node")]
        if self.access.local_node().is_some() {
            return false;
        }
        if self.unsupported || self.request_sub.is_some() {
            return false;
        }
        let escaped_node = escape_graphql_string(self.node_did);
        let escaped_session = escape_graphql_string(self.session_id);
        let query = format!(
            r#"subscription {{ AgentRequest(filter: {{ node_did: {{ _eq: "{escaped_node}" }}, filed_under: {{ node_did: {{ _eq: "{escaped_node}" }}, session_id: {{ _eq: "{escaped_session}" }} }}, session_id: {{ _eq: "{escaped_session}" }} }}) {{ _docID }} }}"#
        );
        match self.access.subscribe(&query).await {
            Ok(sub) => {
                self.request_sub = Some(sub);
                true
            }
            Err(
                ConfigClientError::RemoteSubscriptionRequired | ConfigClientError::BearerRequired,
            ) => {
                self.unsupported = true;
                false
            }
            Err(error) => {
                tracing::warn!(doc_id = %self.doc_id, %error, "edit effect subscription unavailable; falling back to polling");
                false
            }
        }
    }

    async fn wait_for_change(&mut self) {
        #[cfg(feature = "embedded-node")]
        if let Some(sub) = self.local_sub.as_mut() {
            nuclei::select! {
                _ = nuclei::time::sleep(SUBSCRIBED_RECEIPT_FALLBACK) => {}
                batch = sub.recv() => {
                    if batch.is_none() {
                        self.local_sub = None;
                    }
                }
            }
            return;
        }
        if self.edit_sub.is_some() || self.request_sub.is_some() {
            let edit_sub = &mut self.edit_sub;
            let request_sub = &mut self.request_sub;
            nuclei::select! {
                _ = nuclei::time::sleep(SUBSCRIBED_RECEIPT_FALLBACK) => {}
                event = async {
                    match edit_sub.as_mut() {
                        Some(sub) => sub.recv().await,
                        None => std::future::pending().await,
                    }
                } => match event {
                    Ok(Some(_)) => {}
                    Ok(None) => *edit_sub = None,
                    Err(error) => {
                        tracing::warn!(doc_id = %self.doc_id, %error, "edit receipt subscription ended; re-arming");
                        *edit_sub = None;
                    }
                },
                event = async {
                    match request_sub.as_mut() {
                        Some(sub) => sub.recv().await,
                        None => std::future::pending().await,
                    }
                } => match event {
                    Ok(Some(_)) => {}
                    Ok(None) => *request_sub = None,
                    Err(error) => {
                        tracing::warn!(doc_id = %self.doc_id, %error, "edit effect subscription ended; re-arming");
                        *request_sub = None;
                    }
                },
            }
            return;
        }
        nuclei::time::sleep(RECEIPT_POLL).await;
    }
}

async fn answered(
    access: &ConfigAccess,
    doc_id: &str,
    command: &SessionInputEdit,
) -> Result<SessionInputEditReceipt> {
    let query = {
        use gents_protocol::document_query::{
            fields::agent_session_input_edit as fields, Filter, Query, Selection,
        };
        Query::select(Selection::new().field(fields::RECEIPT_JSON))
            .filter(Filter::eq(fields::DOC_ID, doc_id))
            .render()
    };
    let mut wake = AnsweredWake::new(access, doc_id, command);
    loop {
        wake.arm_for_receipt().await;
        let response = access.read(&query).await?;
        let receipt = response["data"]["AgentSessionInputEdit"][0]["receipt_json"]
            .as_str()
            .and_then(|raw| serde_json::from_str::<SessionInputEditReceipt>(raw).ok())
            .filter(|receipt| {
                receipt.validate_for(command).is_ok()
                    && gents_store::identity::verify_did_signature(
                        &command.node_did,
                        &receipt.signing_payload(),
                        &receipt.signature,
                    )
                    .unwrap_or(false)
            });
        match receipt {
            Some(receipt) if receipt.outcome == SessionInputEditOutcome::Rejected => {
                anyhow::bail!("Runtime rejected pending edit: {}", receipt.reason)
            }
            Some(receipt) => {
                if wake.arm_for_effect().await {
                    if effect_visible(access, command, &receipt).await? {
                        return Ok(receipt);
                    }
                } else if effect_visible(access, command, &receipt).await? {
                    return Ok(receipt);
                }
                wake.wait_for_change().await;
            }
            None => wake.wait_for_change().await,
        }
    }
}

/// The local replica may show a receipt before the requests it names.
async fn effect_visible(
    access: &ConfigAccess,
    command: &SessionInputEdit,
    receipt: &SessionInputEditReceipt,
) -> Result<bool> {
    let ids = gents_store::graphql::graphql_string_list_literal(
        command
            .edit
            .selected_request_doc_ids
            .iter()
            .chain(&receipt.request_doc_ids)
            .map(String::as_str),
    );
    let response = access
        .execute(&format!(
            r#"{{ AgentRequest(docIDs: {ids}) {{ _docID request_id lifecycle_state }} }}"#
        ))
        .await?;
    let rows: Vec<AgentRequestRow> =
        serde_json::from_value(response["data"]["AgentRequest"].clone())?;
    let state = |id: &String| {
        rows.iter()
            .find(|row| row.doc_id.as_ref() == Some(id))
            .and_then(|row| row.lifecycle_state)
    };
    Ok(command
        .edit
        .selected_request_doc_ids
        .iter()
        .all(|id| state(id).is_some_and(|state| state != RequestLifecycleState::Pending))
        && receipt.request_doc_ids.iter().all(|id| state(id).is_some()))
}
