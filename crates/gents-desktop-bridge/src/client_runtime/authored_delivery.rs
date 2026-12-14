use super::ClientRuntime;
use anyhow::Result;
use gents_observe::client_projection::observe::RuntimeConnectionStatus;
use gents_protocol::{
    authored_submission::AuthoredSubmission,
    operations::request::{MessageSendInput, RequestOperationError},
    request_admission::AgentRequestCreate,
    request_input::{AttachmentFile, RequestAttachment, RequestInput},
};
use gents_store::client_journal::outbox;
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
        while let Some(record) =
            outbox::next(&self.node, self.node_identity.did(), node_did, None).await?
        {
            nuclei::select! {
                () = self.delivery_cancel.cancelled() => return Ok(()),
                result = self.deliver_authored_record(&record) => { result?; }
            }
        }
        Ok(())
    }

    pub(super) async fn deliver_authored_record(
        &self,
        record: &outbox::Record,
    ) -> Result<gents::client_operations::SubmittedRequest> {
        let authored = record.authored()?;
        match authored {
            AuthoredSubmission::Chat(input) => {
                let access = self.session_queue_access(&record.node_did)?;
                let receipt = if let Some(prepared) = &record.prepared {
                    let create: AgentRequestCreate = serde_json::from_str(prepared)?;
                    let files = signed_files(input.input, &create.input)?;
                    gents_session::operations::request::send_prepared(
                        &access,
                        &self.node_identity,
                        &create,
                        &files,
                    )
                    .await?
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
                                body.input = gents_automation::goal::prepare_client_goal_input(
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
                            outbox::prepare(&self.node, record, &bytes)
                                .await
                                .map_err(RequestOperationError::passthrough_error)?;
                            Ok(())
                        },
                    )
                    .await?
                };
                anyhow::ensure!(
                    receipt.node_did == record.node_did
                        && receipt.request_id == record.submission_id,
                    "runtime receipt crossed the authored binding"
                );
                outbox::acknowledge(&self.node, record, true).await?;
                let receipt = gents::client_operations::SubmittedRequest {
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
                Ok(receipt)
            }
            AuthoredSubmission::Goal(input) => {
                let receipt = self.publish_authored_goal(record).await?;
                anyhow::ensure!(
                    receipt.command_id == record.submission_id,
                    "Goal receipt crossed the authored binding"
                );
                outbox::acknowledge(&self.node, record, true).await?;
                self.stores.ensure(&record.node_did).request_resync();
                Ok(gents::client_operations::SubmittedRequest {
                    request_id: record.submission_id.clone(),
                    session_id: input.session_id,
                    node_did: input.node_did,
                    agent_did: Some(receipt.agent_did),
                    command_run: false,
                })
            }
        }
    }

    pub(super) async fn retain_chat(&self, mut input: MessageSendInput) -> Result<outbox::Record> {
        if !input.input.has_authored_input(&input.content) {
            return Err(RequestOperationError::ContentRequired.into());
        }
        let nonblank = |value: Option<String>| {
            value
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let request_id =
            nonblank(input.request_id.take()).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        input.session_id = Some(gents_protocol::authored_submission::authored_session_id(
            &request_id,
            nonblank(input.session_id.take()).as_deref(),
        ));
        input.request_id = Some(request_id);
        super::writes::ensure_runtime_connection(
            &input.node_did,
            self.connection_for_write(&input.node_did)?.as_ref(),
        )?;
        outbox::reserve(
            &self.node,
            self.node_identity.did(),
            &AuthoredSubmission::Chat(Box::new(input)),
        )
        .await
        .map_err(Into::into)
    }

    pub(super) fn require_reachable(&self, record: &outbox::Record) -> Result<()> {
        if matches!(
            self.stores.runtime_connection(&record.node_did),
            None | Some(
                RuntimeConnectionStatus::Connecting
                    | RuntimeConnectionStatus::Disconnected
                    | RuntimeConnectionStatus::NoEndpoint
            )
        ) {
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

#[cfg(test)]
mod native;
