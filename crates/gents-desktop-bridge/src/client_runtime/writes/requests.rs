use anyhow::{Context, Result};
use gents_observe::client_projection::query::find_request_in_scope;
use gents_protocol::authored_submission::{authored_session_id, AuthoredSubmission};
use gents_protocol::operations::request::{
    MessageSendBody, MessageSendInput, MessageSendRoute, ReissueKind, RequestRef,
    RequestReissueInput,
};
use gents_protocol::row::AgentRequestRow;

use super::{ensure_runtime_connection, observe_submitted_request, ClientRuntime};
use gents_observe::client_operations::SubmittedRequest;
use gents_store::client_error::request_operation_failure;
use gents_store::client_journal::outbox;

fn request_in_scope(
    rows: &[AgentRequestRow],
    request_id: &str,
    node_did: &str,
) -> Result<AgentRequestRow> {
    find_request_in_scope(rows, request_id, Some(node_did))?
        .with_context(|| format!("request {request_id} not found"))
}

fn bind_chat_identity(input: &mut MessageSendInput) {
    let nonblank = |value: Option<String>| {
        value
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let request_id =
        nonblank(input.request_id.take()).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    input.session_id = Some(authored_session_id(
        &request_id,
        nonblank(input.session_id.take()).as_deref(),
    ));
    input.request_id = Some(request_id);
}

impl ClientRuntime {
    pub async fn submit_request(
        &self,
        session_id: &str,
        node_did: &str,
        content: &str,
        agent_did: Option<&str>,
    ) -> Result<SubmittedRequest> {
        self.send_message(MessageSendInput {
            node_did: node_did.to_owned(),
            session_id: Some(session_id.to_owned()),
            agent_did: agent_did.map(str::to_owned),
            content: content.to_owned(),
            ..MessageSendInput::default()
        })
        .await
    }

    /// The optimistic send's one signed create (Lean `ClientOptimisticSend`):
    /// `input.request_id` is the identity the client picked, and a retry with
    /// the same identity is the same request.
    pub async fn send_message(&self, mut input: MessageSendInput) -> Result<SubmittedRequest> {
        let recoverable = input
            .request_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty());
        bind_chat_identity(&mut input);
        if recoverable {
            let route = MessageSendRoute {
                node_did: input.node_did.clone(),
                session_id: input.session_id.clone(),
                request_id: input.request_id.clone(),
            };
            if let Some(receipt) = self.recover_message(&route, Some(&input)).await? {
                return Ok(receipt);
            }
        }
        self.submit_message(input).await
    }

    pub async fn send_message_with<M>(
        &self,
        route: MessageSendRoute,
        message: M,
    ) -> Result<SubmittedRequest>
    where
        M: std::future::Future<Output = Result<MessageSendBody>>,
    {
        self.send_message_with_replay_binding(route, None, message)
            .await
    }

    pub(crate) async fn send_message_with_replay_binding<M>(
        &self,
        route: MessageSendRoute,
        authored_replay: Option<MessageSendInput>,
        message: M,
    ) -> Result<SubmittedRequest>
    where
        M: std::future::Future<Output = Result<MessageSendBody>>,
    {
        if let Some(receipt) = self
            .recover_message(&route, authored_replay.as_ref())
            .await?
        {
            return Ok(receipt);
        }
        let body = message.await?;
        let mut input = MessageSendInput {
            node_did: route.node_did,
            session_id: route.session_id,
            request_id: route.request_id,
            agent_did: body.agent_did,
            content: body.content,
            input: body.input,
            delivery: body.delivery,
            valid_until: body.valid_until,
            mailbox_item_id: body.mailbox_item_id,
        };
        bind_chat_identity(&mut input);
        self.submit_message(input).await
    }

    async fn recover_message(
        &self,
        route: &MessageSendRoute,
        authored_replay: Option<&MessageSendInput>,
    ) -> Result<Option<SubmittedRequest>> {
        if let (Some(request_id), Some(session_id)) = (&route.request_id, &route.session_id) {
            let acknowledged = outbox::lookup(
                self.journal_store(),
                self.node_identity.did(),
                &route.node_did,
                request_id,
            )
            .await?
            .is_some_and(|record| !record.pending);
            let observed = self
                .stores
                .snapshot(&route.node_did)
                .requests
                .iter()
                .any(|row| {
                    row.request_id == *request_id
                        && row.session_id.as_ref() == Some(session_id)
                        && row.node_did.as_ref() == Some(&route.node_did)
                });
            let connected = self.stores.runtime_connection(&route.node_did)
                == Some(
                    gents_observe::client_projection::observe::RuntimeConnectionStatus::Connected,
                );
            if acknowledged || observed || connected {
                let access = self.session_queue_access(&route.node_did)?;
                if let Some(receipt) = gents_session::operations::request::recover_send(
                    &access,
                    &self.node_identity,
                    route,
                )
                .await?
                {
                    // Lookup of the binding follows observation of the receipt
                    // (`ClientAuthoredOutbox.requiresRetainedChatBinding`): any
                    // concurrent publisher reserved durably before producing
                    // `receipt`, and `record.digest` survives acknowledgement.
                    let retained = outbox::lookup(
                        self.journal_store(),
                        self.node_identity.did(),
                        &route.node_did,
                        request_id,
                    )
                    .await?;
                    if outbox::requires_retained_chat_binding(
                        authored_replay.is_some(),
                        retained.is_some(),
                    ) {
                        if let (Some(replay_input), Some(record)) = (authored_replay, retained) {
                            let expected = outbox::canonical_digest(&AuthoredSubmission::Chat(
                                Box::new(replay_input.clone()),
                            ))?;
                            anyhow::ensure!(
                                expected == record.digest,
                                outbox::OutboxError::Binding
                            );
                        }
                    }
                    return Ok(Some(SubmittedRequest {
                        request_id: receipt.request_id,
                        session_id: receipt.session_id,
                        node_did: receipt.node_did,
                        agent_did: receipt.agent_did,
                        command_run: false,
                    }));
                }
            }
        }
        Ok(None)
    }

    async fn submit_message(&self, input: MessageSendInput) -> Result<SubmittedRequest> {
        let steer = input.delivery == gents_protocol::operations::request::DeliveryChoice::Steer;
        self.refuse_files(
            &input.node_did,
            input.request_id.as_deref(),
            &input.input.attachments,
        )
        .await?;
        let session_id = input
            .session_id
            .clone()
            .context("the submission has no session")?;
        let agent_did = input.agent_did.clone();
        let record = self.retain_chat(input).await?;
        if !record.pending {
            return Ok(SubmittedRequest {
                request_id: record.submission_id.clone(),
                node_did: record.node_did.clone(),
                session_id,
                agent_did,
                command_run: false,
            });
        }
        self.require_reachable(&record)?;
        self.deliver_through(&record, steer).await
    }

    /// The request as `node_did`'s store shows it.
    pub fn request_in_scope(&self, request_id: &str, node_did: &str) -> Result<AgentRequestRow> {
        request_in_scope(
            &self.stores.snapshot(node_did).requests,
            request_id,
            node_did,
        )
    }

    pub async fn retry_request(&self, parent: &AgentRequestRow) -> Result<SubmittedRequest> {
        let node_did = parent
            .node_did
            .as_deref()
            .context("retry parent has no node_did")?;
        let parent_ref = RequestRef {
            node_did: node_did.to_owned(),
            requester_did: parent.requester_did.clone(),
            request_id: parent.request_id.clone(),
        };
        self.reissue(
            ReissueKind::Retry,
            parent_ref,
            Some(&parent.input.clone().unwrap_or_default()),
        )
        .await
    }

    async fn reissue(
        &self,
        kind: ReissueKind,
        parent: RequestRef,
        _parent_input: Option<&gents_protocol::request_input::RequestInput>,
    ) -> Result<SubmittedRequest> {
        let node_did = parent.node_did.clone();
        let peer_record = self.connection_for_write(&node_did)?;
        ensure_runtime_connection(&node_did, peer_record.as_ref())?;
        let (signer, _, _) = self
            .request_authority(&node_did, peer_record.as_ref())
            .await?;
        let parent_request_id = parent.request_id.clone();
        let result = gents_session::operations::request::reissue(
            &self.session_queue_access(&node_did)?,
            signer.as_ref(),
            RequestReissueInput {
                kind,
                parent,
                request_id: None,
            },
        )
        .await;
        let operation = format!("{} request", kind.as_str());
        match result {
            Ok(receipt) => {
                let result = observe_submitted_request(
                    &self.stores.ensure(&node_did),
                    SubmittedRequest {
                        request_id: receipt.request_id,
                        session_id: receipt.session_id,
                        node_did: receipt.node_did,
                        agent_did: receipt.agent_did,
                        command_run: false,
                    },
                    self.refresh_node(&node_did),
                )
                .await;
                self.clear_mutation_error();
                tracing::info!(
                    target: "gents_desktop_core::writes",
                    action = %format!("chat_{}", kind.as_str()),
                    row_id = %result.request_id,
                    parent_request_id = %parent_request_id,
                    "desktop write saved"
                );
                Ok(result)
            }
            Err(error) => {
                Err(self.record_mutation_error(&operation, request_operation_failure(error)))
            }
        }
    }
}
