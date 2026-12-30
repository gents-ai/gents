use super::ClientRuntime;
use anyhow::{Context, Result};
use gents_observe::client_projection::observe::RuntimeConnectionStatus;
use gents_protocol::{
    authored_submission::AuthoredSubmission,
    operations::request::{MessageSendInput, MessageSendRoute, RequestOperationError},
    request_admission::AgentRequestCreate,
    request_input::{AttachmentFile, RequestAttachment, RequestInput},
};
use gents_store::client_journal::outbox;
use gents_store::runtime_status::FilesRefused;
use std::sync::{atomic::Ordering, Arc};

#[derive(Debug, thiserror::Error)]
#[error("Your submission is saved on this client and will be sent when this runtime reconnects.")]
pub struct SavedForDelivery {
    pub node_did: String,
    pub submission_id: String,
    pub session_id: String,
    pub agent_did: Option<String>,
}

impl SavedForDelivery {
    pub fn in_error<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_source::<Self>(error)
    }
}

/// What became of a saved submission the person took back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum SubmissionWithdrawal {
    /// Taken back; the runtime was asked and does not have it.
    Withdrawn,
    /// Taken back, but it may still arrive: the runtime could not be asked, or
    /// a send of it was already on its way.
    WithdrawnUnasked,
    /// The runtime has it; nothing was removed.
    Delivered,
}

/// The files a saved submission goes out with: the ones the person attached,
/// when they are the ones the request was signed over.
pub(super) fn signed_files(
    input: RequestInput<RequestAttachment>,
    signed: &RequestInput,
) -> Result<Vec<AttachmentFile>> {
    let (original, files) = input.freeze()?;
    anyhow::ensure!(
        original.attachments == signed.attachments,
        "The saved files are not the ones that were signed, so nothing was sent. Discard this and attach the files again."
    );
    Ok(files)
}

impl ClientRuntime {
    pub fn start_authored_delivery(self: &Arc<Self>) {
        if self.delivery_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let owner = Arc::downgrade(self);
        let mut updates = self.store_updates();
        let mut directory = self.runtime_connection_updates();
        let cancel = self.delivery_cancel.clone();
        nuclei::spawn(async move {
            let mut observed: rapidhash::RapidHashMap<
                String,
                Option<(RuntimeConnectionStatus, u64)>,
            > = Default::default();
            // The last ask about each node whose recheck is due.
            let mut asked: rapidhash::RapidHashMap<String, super::access::Recheck> =
                Default::default();
            // Nodes for which we already triggered an immediate post-approval
            // reconnect while still refused; further refusals follow backoff.
            let mut approved_reconnected: rapidhash::RapidHashSet<String> = Default::default();
            loop {
                let Some(core) = owner.upgrade() else {
                    break;
                };
                let mut next_recheck: Option<nuclei::time::Instant> = None;
                let connections = core.runtime_connections();
                asked.retain(|node_did, _| {
                    connections
                        .iter()
                        .any(|connection| &connection.node_did == node_did)
                });
                approved_reconnected.retain(|node_did| {
                    connections
                        .iter()
                        .any(|connection| &connection.node_did == node_did)
                });
                for connection in connections {
                    let observation = core
                        .stores()
                        .runtime_connection_observation(&connection.node_did);
                    let status = observation.map(|(status, _)| status);
                    let changed = observed.insert(connection.node_did.clone(), observation)
                        != Some(observation);
                    // Level-triggered: a waiting client stays refused when the node
                    // declines it, so the request is asked about again on a cadence
                    // until the saved answer accounts for the connection.
                    let saved = connection.access_state;
                    if super::access::recheck_due(
                        connection.access_request.is_some(),
                        saved,
                        status,
                    ) {
                        let now = nuclei::time::Instant::now();
                        let previous = asked
                            .get(&connection.node_did)
                            .filter(|last| last.covers(changed, saved))
                            .copied();
                        if saved != Some(gents_protocol::client_access::ClientAccessState::Approved)
                            || status != Some(RuntimeConnectionStatus::Refused)
                        {
                            approved_reconnected.remove(&connection.node_did);
                        }
                        if previous.is_none_or(|last| last.due_at() <= now) {
                            if saved
                                == Some(gents_protocol::client_access::ClientAccessState::Approved)
                                && status == Some(RuntimeConnectionStatus::Refused)
                                && approved_reconnected.insert(connection.node_did.clone())
                            {
                                core.request_runtime_reconnect(Some(&connection.node_did))
                                    .await;
                            }
                            let answer = match nuclei::time::timeout(
                                super::access::ACCESS_STATUS_BOUND,
                                core.runtime_access_status(&connection.node_did),
                            )
                            .await
                            {
                                Ok(Ok(receipt)) => Some(receipt.state),
                                Ok(Err(error)) => {
                                    tracing::debug!(node_did = %connection.node_did, error = %format!("{error:#}"), "client access status is unavailable");
                                    None
                                }
                                Err(_) => {
                                    tracing::debug!(node_did = %connection.node_did, "client access status timed out");
                                    None
                                }
                            };
                            let finished = nuclei::time::Instant::now();
                            asked.insert(
                                connection.node_did.clone(),
                                super::access::next_recheck(
                                    previous.map(|last| last.interval),
                                    status,
                                    saved,
                                    answer,
                                    finished,
                                ),
                            );
                        }
                        if let Some(due_at) =
                            asked.get(&connection.node_did).map(|last| last.due_at())
                        {
                            next_recheck =
                                Some(next_recheck.map_or(due_at, |next| next.min(due_at)));
                        }
                    } else {
                        asked.remove(&connection.node_did);
                        approved_reconnected.remove(&connection.node_did);
                    }
                    if changed && status == Some(RuntimeConnectionStatus::Connected) {
                        if let Some(endpoint) =
                            core.operator_observation_graphql(&connection.node_did)
                        {
                            core.owed
                                .settle(&connection, endpoint, core.stores().clone());
                        }
                        if let Err(error) = core.deliver_authored_for(&connection.node_did).await {
                            tracing::warn!(node_did = %connection.node_did, error = %format!("{error:#}"), "authored delivery remains retained");
                        }
                    }
                }
                drop(core);
                let recheck = async {
                    match next_recheck {
                        Some(deadline) => nuclei::time::sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                };
                nuclei::select! {
                    () = cancel.cancelled() => break,
                    result = updates.changed() => if result.is_err() { break; },
                    result = directory.changed() => if result.is_err() { break; },
                    () = recheck => {}
                }
            }
        })
        .detach();
    }

    pub async fn deliver_authored_for(&self, node_did: &str) -> Result<()> {
        let _delivery = self.delivery_lock.lock().await;
        nuclei::select! {
            () = self.delivery_cancel.cancelled() => Ok(()),
            result = self.deliver_saved(node_did, None, false) => {
                result.and_then(|(_, unread)| unread.map_or(Ok(()), Err))
            }
        }
    }

    /// Delivers `record` after everything saved before it, or alone when it
    /// steers a turn.
    pub(super) async fn deliver_through(
        &self,
        record: &outbox::Record,
        steer: bool,
    ) -> Result<gents_observe::client_operations::SubmittedRequest> {
        let _delivery = self.delivery_lock.lock().await;
        let id = record.submission_id.as_str();
        let (receipt, unread) = self
            .deliver_saved(&record.node_did, Some(id), steer)
            .await?;
        if let Some(receipt) = receipt {
            return Ok(receipt);
        }
        match outbox::lookup(
            self.journal_store(),
            &record.client_did,
            &record.node_did,
            id,
        )
        .await?
        {
            Some(saved) if saved.pending => {
                Err(unread.unwrap_or_else(|| self.files_refused(&record.node_did).into()))
            }
            Some(saved) if saved.withdrawn.is_none() => self.deliver_authored_record(record).await,
            _ => Err(outbox::OutboxError::Withdrawn.into()),
        }
    }

    /// Delivers what is saved for `node_did` in the order it was written, up to
    /// `until`. Files the runtime cannot take, or whose answer cannot be read,
    /// stay saved and the rest goes on; the error of an unread answer comes
    /// back. The caller holds the delivery lock.
    async fn deliver_saved(
        &self,
        node_did: &str,
        until: Option<&str>,
        steer: bool,
    ) -> Result<(
        Option<gents_observe::client_operations::SubmittedRequest>,
        Option<anyhow::Error>,
    )> {
        let steer = until.filter(|_| steer);
        let (mut takes_files, mut unread) = (None, None);
        loop {
            let pending =
                outbox::pending(self.journal_store(), self.node_identity.did(), node_did).await?;
            if takes_files.is_none()
                && outbox::next(&pending, Some(true), steer).is_some_and(outbox::Record::has_files)
            {
                takes_files = Some(match self.takes_files(node_did).await {
                    Ok(takes) => Some(takes),
                    Err(error) => {
                        unread = Some(error);
                        None
                    }
                });
            }
            let Some(record) = outbox::next(&pending, takes_files.unwrap_or(Some(true)), steer)
            else {
                return Ok((None, unread));
            };
            match self.deliver_authored_record_step(record).await? {
                DeliveryStep::Delivered(receipt) => {
                    if until == Some(record.submission_id.as_str()) {
                        return Ok((Some(receipt), None));
                    }
                }
                DeliveryStep::RefusedQuestionReply(error) => {
                    if until == Some(record.submission_id.as_str()) {
                        return Err(error);
                    }
                    tracing::warn!(
                        node_did,
                        submission_id = %record.submission_id,
                        error = %format!("{error:#}"),
                        "discarded refused retained question reply so subsequent sends proceed"
                    );
                }
            }
        }
    }

    pub(super) async fn takes_files(&self, node_did: &str) -> Result<bool> {
        let endpoint = self
            .operator_graphql(node_did)
            .with_context(|| format!("runtime {node_did} has no authenticated endpoint"))?;
        gents_store::runtime_status::takes_files(&endpoint, node_did).await
    }

    pub(super) fn files_refused(&self, node_did: &str) -> FilesRefused {
        let connections = self.runtime_connections();
        let saved = connections
            .into_iter()
            .find(|connection| connection.node_did == node_did);
        FilesRefused {
            runtime: saved.map_or_else(|| node_did.to_owned(), |connection| connection.label),
        }
    }

    /// Why the runtime takes none of these files, by its answer now. A runtime
    /// that cannot be reached or read refuses nothing.
    pub(crate) async fn files_refusal(
        &self,
        node_did: &str,
        files: &[RequestAttachment],
    ) -> Option<FilesRefused> {
        if files.is_empty() || !self.reachable(node_did) {
            return None;
        }
        match self.takes_files(node_did).await {
            Ok(takes) => (!takes).then(|| self.files_refused(node_did)),
            Err(error) => {
                tracing::debug!(node_did, error = %format!("{error:#}"), "the runtime's request version is unknown");
                None
            }
        }
    }

    /// Refuses a submission's files before it is saved. One already delivered
    /// keeps its receipt.
    pub(super) async fn refuse_files(
        &self,
        node_did: &str,
        submission_id: Option<&str>,
        files: &[RequestAttachment],
    ) -> Result<()> {
        let Some(refused) = self.files_refusal(node_did, files).await else {
            return Ok(());
        };
        if let Some(id) = submission_id {
            let saved =
                outbox::lookup(self.journal_store(), self.node_identity.did(), node_did, id)
                    .await?;
            if saved.is_some_and(|saved| !saved.pending) {
                return Ok(());
            }
        }
        Err(refused.into())
    }

    /// Takes a saved submission back, unless the runtime has it.
    pub async fn withdraw_submission(
        &self,
        node_did: &str,
        session_id: &str,
        submission_id: &str,
    ) -> Result<SubmissionWithdrawal> {
        let _delivery = self.delivery_lock.lock().await;
        let asked = if self.reachable(node_did) {
            // A runtime that stops answering must not hold the delivery lock.
            let answer = nuclei::time::timeout(
                super::access::ACCESS_STATUS_BOUND,
                self.runtime_holds(node_did, session_id, submission_id),
            );
            match answer.await {
                Ok(Ok(held)) => Some(held),
                Ok(Err(error)) => {
                    tracing::debug!(node_did, submission_id, error = %format!("{error:#}"), "the runtime could not be asked for a saved submission");
                    None
                }
                Err(_) => None,
            }
        } else {
            None
        };
        if asked == Some(true) {
            return Ok(SubmissionWithdrawal::Delivered);
        }
        let client = self.node_identity.did();
        Ok(
            match outbox::withdraw(self.journal_store(), client, node_did, submission_id).await? {
                outbox::Withdrawal::Withdrawn if asked.is_some() => SubmissionWithdrawal::Withdrawn,
                outbox::Withdrawal::Withdrawn | outbox::Withdrawal::InDoubt => {
                    SubmissionWithdrawal::WithdrawnUnasked
                }
                outbox::Withdrawal::Delivered => SubmissionWithdrawal::Delivered,
                outbox::Withdrawal::Refused => return Err(outbox::OutboxError::Binding.into()),
            },
        )
    }

    /// Whether the runtime has the message or the Goal command of this identity.
    async fn runtime_holds(
        &self,
        node_did: &str,
        session_id: &str,
        submission_id: &str,
    ) -> Result<bool> {
        let access = self.session_queue_access(node_did)?;
        let route = MessageSendRoute {
            node_did: node_did.to_owned(),
            session_id: Some(session_id.to_owned()),
            request_id: Some(submission_id.to_owned()),
        };
        let message =
            gents_session::operations::request::recover_send(&access, &self.node_identity, &route)
                .await?;
        Ok(message.is_some()
            || gents_observe::goal::holds_session_goal_control(
                &access,
                node_did,
                session_id,
                submission_id,
            )
            .await?)
    }

    pub(super) async fn deliver_authored_record(
        &self,
        record: &outbox::Record,
    ) -> Result<gents_observe::client_operations::SubmittedRequest> {
        match self.deliver_authored_record_step(record).await? {
            DeliveryStep::Delivered(receipt) => Ok(receipt),
            DeliveryStep::RefusedQuestionReply(error) => Err(error),
        }
    }

    async fn deliver_authored_record_step(&self, record: &outbox::Record) -> Result<DeliveryStep> {
        let authored = record.authored()?;
        match authored {
            AuthoredSubmission::Chat(input) => {
                let access = self.session_queue_access(&record.node_did)?;
                let send_result = if let Some(prepared) = &record.prepared {
                    let create: AgentRequestCreate = serde_json::from_str(prepared)?;
                    let files = signed_files(input.input, &create.input)?;
                    gents_session::operations::request::send_prepared(
                        &access,
                        &self.node_identity,
                        &create,
                        &files,
                    )
                    .await
                } else {
                    let (route, body) = input.into_parts();
                    let prepared_access = access.clone();
                    gents_session::operations::request::send_retaining(
                        &access,
                        &self.node_identity,
                        route,
                        |node, session| async move {
                            let mut body = body;
                            if body.input.goal_assignment.is_none() {
                                body.input = gents_observe::goal::prepare_client_goal_input(
                                    &prepared_access,
                                    &self.node_identity,
                                    &node,
                                    &session,
                                    body.input,
                                )
                                .await
                                .map_err(RequestOperationError::passthrough)?;
                            }
                            Ok(body)
                        },
                        |create| async move {
                            let bytes = serde_json::to_string(&create)
                                .map_err(RequestOperationError::passthrough_error)?;
                            outbox::prepare(self.journal_store(), record, &bytes)
                                .await
                                .map_err(RequestOperationError::passthrough_error)?;
                            Ok(())
                        },
                    )
                    .await
                };
                let receipt = match send_result {
                    Ok(receipt) => receipt,
                    Err(error @ RequestOperationError::QuestionCause { .. }) => {
                        outbox::withdraw(
                            self.journal_store(),
                            &record.client_did,
                            &record.node_did,
                            &record.submission_id,
                        )
                        .await?;
                        self.stores.ensure(&record.node_did).request_resync();
                        return Ok(DeliveryStep::RefusedQuestionReply(
                            gents_store::client_error::request_operation_failure(error),
                        ));
                    }
                    Err(error) => return Err(error.into()),
                };
                anyhow::ensure!(
                    receipt.node_did == record.node_did
                        && receipt.request_id == record.submission_id,
                    "runtime receipt crossed the authored binding"
                );
                outbox::acknowledge(self.journal_store(), record, true).await?;
                let receipt = gents_observe::client_operations::SubmittedRequest {
                    request_id: receipt.request_id,
                    session_id: receipt.session_id,
                    node_did: receipt.node_did,
                    agent_did: receipt.agent_did,
                    command_run: false,
                };
                self.stores
                    .ensure(&record.node_did)
                    .set_focused_request_id(Some(receipt.request_id.clone()));
                self.stores.ensure(&record.node_did).request_resync();
                Ok(DeliveryStep::Delivered(receipt))
            }
            AuthoredSubmission::Goal(input) => {
                let receipt = self.publish_authored_goal(record).await?;
                anyhow::ensure!(
                    receipt.command_id == record.submission_id,
                    "Goal receipt crossed the authored binding"
                );
                outbox::acknowledge(self.journal_store(), record, true).await?;
                self.stores.ensure(&record.node_did).request_resync();
                Ok(DeliveryStep::Delivered(
                    gents_observe::client_operations::SubmittedRequest {
                        request_id: record.submission_id.clone(),
                        session_id: input.session_id,
                        node_did: input.node_did,
                        agent_did: Some(receipt.agent_did),
                        command_run: false,
                    },
                ))
            }
        }
    }

    pub(super) async fn retain_chat(&self, input: MessageSendInput) -> Result<outbox::Record> {
        if !input.input.has_authored_input(&input.content) {
            return Err(RequestOperationError::ContentRequired.into());
        }
        super::writes::ensure_runtime_connection(
            &input.node_did,
            self.connection_for_write(&input.node_did)?.as_ref(),
        )?;
        outbox::reserve(
            self.journal_store(),
            self.node_identity.did(),
            &AuthoredSubmission::Chat(Box::new(input)),
        )
        .await
        .map_err(Into::into)
    }

    fn reachable(&self, node_did: &str) -> bool {
        !matches!(
            self.stores.runtime_connection(node_did),
            None | Some(
                RuntimeConnectionStatus::Connecting
                    | RuntimeConnectionStatus::Disconnected
                    | RuntimeConnectionStatus::NoEndpoint
            )
        )
    }

    pub(super) fn require_reachable(&self, record: &outbox::Record) -> Result<()> {
        if !self.reachable(&record.node_did) {
            let authored = record.authored()?;
            let agent_did = match &authored {
                AuthoredSubmission::Chat(input) => input.agent_did.clone(),
                AuthoredSubmission::Goal(input) => input.agent_did.clone(),
            };
            return Err(SavedForDelivery {
                agent_did,
                node_did: record.node_did.clone(),
                submission_id: record.submission_id.clone(),
                session_id: record
                    .authored()?
                    .session_id()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow::anyhow!("the retained submission has no session"))?,
            }
            .into());
        }
        Ok(())
    }
}

enum DeliveryStep {
    Delivered(gents_observe::client_operations::SubmittedRequest),
    RefusedQuestionReply(anyhow::Error),
}

#[cfg(test)]
mod native;
