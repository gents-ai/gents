use anyhow::{Context, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use serde::Deserialize;

use std::sync::Arc;

use gents_protocol::request_lifecycle::SessionMessageCause;

use super::plan::{Plan, PlannedWrite};
use super::SessionMessageGoals;

/// How an accepted call ended without a result before it was dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallTerminal {
    Failed,
    TimedOut,
    Cancelled,
}

/// The accepted `session_message` tool call that a commit dispatches. A
/// reloaded call carries the signer of the call it was reloaded from, so a
/// commit outcome observed after an unconfirmed publication is still written
/// as the same managed Agent.
#[cfg(feature = "embedded-node")]
pub trait SessionMessageCall: Sized + Send + Sync {
    type ReceiptBinding: Send + Sync;
    type DispatchStart: Send + Sync;
    /// Proof that the request's admission gate is held across the dispatch transaction.
    type Admission: Send + Sync;

    fn doc_id(&self) -> Option<&str>;
    fn actor(&self) -> &identity::Did;
    fn node_did(&self) -> &str;
    fn session_id(&self) -> &str;
    fn requester_did(&self) -> Option<&str>;
    fn request_doc_id(&self) -> Option<&str>;
    fn tool_call_id(&self) -> &str;
    fn is_pending(&self) -> bool;
    fn is_running(&self) -> bool;
    fn has_started(&self) -> bool;
    fn unsuccessful_terminal(&self) -> Option<ToolCallTerminal>;
    fn access(&self) -> Result<gents_store::config_client::ConfigAccess>;
    fn background_receipt_binding(&self) -> Result<Self::ReceiptBinding>;
    fn dispatch_start(&self) -> Result<Self::DispatchStart>;
    fn mark_started(&mut self, started_at: chrono::DateTime<chrono::Utc>);

    /// The durable row `doc_id` read as this call's actor and scope, holding
    /// this call's signer.
    fn reload(
        &self,
        node: &Arc<EmbeddedNode>,
        doc_id: &str,
    ) -> impl std::future::Future<Output = Result<Option<Self>>> + Send;

    fn admission(&self) -> impl std::future::Future<Output = Result<Self::Admission>> + Send;

    fn start_running_in_txn(
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        start: &Self::DispatchStart,
        admission: &Self::Admission,
    ) -> impl std::future::Future<Output = Result<Option<chrono::DateTime<chrono::Utc>>>> + Send;

    fn publish_background_receipt_in_txn(
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        binding: &Self::ReceiptBinding,
        receipt: &str,
    ) -> impl std::future::Future<
        Output = Result<Vec<gents_store::config_client::session_children::SessionChildTarget>>,
    > + Send;

    /// The rendered result text of the call row, or `None` before it has one.
    fn load_result_text(
        access: &gents_store::config_client::ConfigAccess,
        tool_call_doc_id: &str,
        node_did: &str,
        session_id: &str,
        requester_did: Option<&str>,
    ) -> impl std::future::Future<Output = Result<Option<String>>> + Send;
}

#[derive(Debug, Clone, serde::Serialize, Deserialize)]
pub struct SessionMessageReceipt {
    pub ok: bool,
    pub session_id: String,
    pub request_id: String,
    pub request_doc_id: String,
    pub tool_call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    pub await_mode: String,
    pub status: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CommitError {
    #[error(transparent)]
    Steer(#[from] crate::request::lifecycle::queue::SteerAdmissionRefusal),
    #[error(fmt = gents_protocol::error_chain::held)]
    Access(#[from] gents_store::config_client::ConfigClientError),
    #[error(fmt = gents_protocol::error_chain::held)]
    Other(#[from] anyhow::Error),
    #[error("session-message commit is unconfirmed")]
    Unconfirmed(#[source] Box<CommitError>),
    #[error("session-message tool became {state:?} before dispatch")]
    ObservedTerminal { state: ToolCallTerminal },
}

impl gents_store::config_client::TransactionFailure for CommitError {
    fn config_client_error(&self) -> Option<&gents_store::config_client::ConfigClientError> {
        match self {
            Self::Access(error) => Some(error),
            Self::Other(error) => {
                gents_store::config_client::TransactionFailure::config_client_error(error)
            }
            Self::Steer(_) => None,
            Self::Unconfirmed(error) => {
                gents_store::config_client::TransactionFailure::config_client_error(error.as_ref())
            }
            Self::ObservedTerminal { .. } => None,
        }
    }

    fn rerun_requested(&self) -> Option<&gents_store::config_client::RerunNote> {
        match self {
            Self::Access(error) => {
                gents_store::config_client::TransactionFailure::rerun_requested(error)
            }
            Self::Other(error) => {
                gents_store::config_client::TransactionFailure::rerun_requested(error)
            }
            Self::Unconfirmed(error) => {
                gents_store::config_client::TransactionFailure::rerun_requested(error.as_ref())
            }
            Self::Steer(_) | Self::ObservedTerminal { .. } => None,
        }
    }
}

#[cfg(feature = "embedded-node")]
pub async fn commit<C>(
    node: &Arc<EmbeddedNode>,
    goals: &dyn SessionMessageGoals,
    cause: &SessionMessageCause,
    lifecycle: &mut C,
    plan: Plan,
    report_delivery: bool,
) -> std::result::Result<SessionMessageReceipt, CommitError>
where
    C: SessionMessageCall,
{
    let new_child = agent_new_create(&plan).cloned();
    let expected_request = match &plan.write {
        PlannedWrite::Request { create, .. } | PlannedWrite::Goal { create, .. } => {
            (create.request_id.clone(), create.session_id.clone())
        }
    };
    let mut changes = new_child
        .as_ref()
        .map(|_| gents_store::subscription_source::subscribe_collections(node, ["AgentToolCall"]))
        .transpose()?;
    let error = match Box::pin(commit_once(
        node,
        goals,
        cause,
        lifecycle,
        plan,
        report_delivery,
    ))
    .await
    {
        Ok(receipt) => {
            if new_child.is_some() {
                complete_new_child_relationships(node, lifecycle, &receipt).await;
            }
            return Ok(receipt);
        }
        Err(error) => error,
    };
    if let (CommitError::Unconfirmed(_), Some(expected)) = (&error, new_child.as_ref()) {
        let changes = changes
            .as_mut()
            .expect("new child subscribed before publication");
        return Box::pin(observe_unconfirmed_child(
            node, cause, lifecycle, expected, changes,
        ))
        .await;
    }
    let doc_id = lifecycle
        .doc_id()
        .context("session-message row lacks physical identity")?
        .to_owned();
    let durable = lifecycle
        .reload(node, &doc_id)
        .await?
        .context("session-message row disappeared after its commit failed")?;
    if durable.is_pending() {
        return Err(error);
    }
    let receipt = load_receipt::<C>(
        &lifecycle.access()?,
        &doc_id,
        lifecycle.node_did(),
        lifecycle.session_id(),
        lifecycle.requester_did(),
    )
    .await?
    .filter(|_| durable.is_running())
    .with_context(|| format!("session-message commit outcome is unknown after: {error:#}"))?;
    if receipt.request_id != expected_request.0
        || receipt.session_id != expected_request.1
        || receipt.tool_call_id != lifecycle.tool_call_id()
    {
        return Err(anyhow::anyhow!(
            "committed session-message receipt differs from the planned request"
        )
        .into());
    }
    if let Some(expected) = new_child {
        if receipt.request_id != expected.request_id || receipt.session_id != expected.session_id {
            return Err(anyhow::anyhow!(
                "committed child receipt differs from the planned request"
            )
            .into());
        }
        complete_new_child_relationships(node, lifecycle, &receipt).await;
    }
    *lifecycle = durable;
    Ok(receipt)
}

#[cfg(feature = "embedded-node")]
async fn observe_unconfirmed_child<C>(
    node: &Arc<EmbeddedNode>,
    cause: &SessionMessageCause,
    lifecycle: &mut C,
    expected: &gents_protocol::request_admission::AgentRequestCreate,
    changes: &mut gents_store::subscription_source::ChangeSubscription,
) -> std::result::Result<SessionMessageReceipt, CommitError>
where
    C: SessionMessageCall,
{
    enum Observation<C> {
        Receipt(Box<C>, SessionMessageReceipt),
        Terminal(ToolCallTerminal),
    }
    let access = lifecycle.access()?;
    let tool_doc_id = lifecycle
        .doc_id()
        .context("unconfirmed session-message lacks its tool document")?
        .to_owned();
    loop {
        let observed: anyhow::Result<_> = async {
            let durable = lifecycle.reload(node, &tool_doc_id).await?;
            let Some(durable) = durable else {
                return Ok(None);
            };
            if let Some(state) = durable
                .unsuccessful_terminal()
                .filter(|_| !durable.has_started())
            {
                return Ok(Some(Observation::Terminal(state)));
            }
            let Some(receipt) = load_receipt::<C>(
                &access,
                &tool_doc_id,
                lifecycle.node_did(),
                lifecycle.session_id(),
                lifecycle.requester_did(),
            )
            .await?
            else {
                return Ok(None);
            };
            if !durable.has_started()
                || receipt.request_id != expected.request_id
                || receipt.session_id != expected.session_id
                || receipt.tool_call_id != lifecycle.tool_call_id()
            {
                return Ok(None);
            }
            let rendered = {
                use gents_protocol::document_query::{
                    fields::agent_request as fields, Filter, Query, Selection,
                };
                Query::select(Selection::owned(
                    gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
                ))
                .filter(Filter::eq(fields::DOC_ID, &receipt.request_doc_id))
                .limit(2)
                .render()
            };
            let response = access.read(&rendered).await?;
            let Some([row]) = response["data"]["AgentRequest"].as_array().map(Vec::as_slice) else {
                return Ok(None);
            };
            let row: gents_protocol::row::AgentRequestRow = serde_json::from_value(row.clone())?;
            if row.doc_id.as_deref() != Some(receipt.request_doc_id.as_str())
                || row.request_id != expected.request_id
                || row.node_did.as_deref() != Some(cause.caller_node_did.as_str())
                || row.session_id.as_deref() != Some(expected.session_id.as_str())
                || row.agent_did.as_deref() != Some(expected.agent_did.as_str())
                || row.requester_did.as_deref() != Some(cause.caller_agent_did.as_str())
                || row.admission_signer_did.as_deref() != Some(cause.caller_agent_did.as_str())
                || row.admission_kind.as_deref() != Some("client")
                || row.caused_by_parent_request_doc_id.as_deref() != Some(cause.caller_request_doc_id.as_str())
                || row.caused_by_parent_tool_call_doc_id.as_deref() != Some(tool_doc_id.as_str())
                || row.session_doc_id.as_deref().is_none_or(str::is_empty)
                || row.agent_doc_id.as_deref().is_none_or(str::is_empty)
            {
                return Ok(None);
            }
            let mut bound = expected.clone();
            bound.admission = gents_protocol::request_admission::AgentRequestAdmissionRecord::client(
                &cause.caller_agent_did,
            );
            bound.session_doc_id.clone_from(&row.session_doc_id);
            bound.agent_doc_id.clone_from(&row.agent_doc_id);
            if !gents_store::identity::request_receipt::signed_request_matches_create(&row, &bound)? {
                return Ok(None);
            }
            let session_doc = row.session_doc_id.as_deref().expect("nonempty session binding");
            let agent_doc = row.agent_doc_id.as_deref().expect("nonempty agent binding");
            let exact_targets = access.transact_readonly("session_message.observe_unconfirmed_targets", |txn| {
                let request_doc = receipt.request_doc_id.as_str();
                Box::pin(async move {
                    let request_owners = txn.document_owners("AgentRequest", &[request_doc.to_owned()]).await?;
                    let session_owners = txn.document_owners("AgentSession", &[session_doc.to_owned()]).await?;
                    let owned = |owners: &[query::owners::DocumentOwnerObservation], doc: &str| {
                        owners.len() == 1 && owners[0].doc_id == doc && owners[0].visible
                            && owners[0].owner.as_ref().is_some_and(|owner| owner.as_str() == cause.caller_agent_did)
                    };
                    if !owned(&request_owners, request_doc) || !owned(&session_owners, session_doc) {
                        return Ok::<_, anyhow::Error>(false);
                    }
                    let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(txn, &expected.node_did, &expected.session_id).await?;
                    let agent = gents_documents::read_desired_state_record_in_txn(
                        txn, gents_store::collection::Collection::Agent, &expected.node_did, &expected.agent_did,
                    ).await?;
                    Ok(session.is_some_and(|session| session.doc_id == session_doc
                        && session.session.requester_did.as_deref() == Some(expected.requester_did.as_str())
                        && session.session.agent_did == expected.agent_did)
                        && agent.is_some_and(|(doc, _)| doc == agent_doc))
                })
            }).await?;
            if !exact_targets {
                return Ok(None);
            }
            let Some(source) = expected.input.started_by.as_ref() else {
                return Ok(None);
            };
            let target = gents_protocol::session::SessionScope {
                node_did: expected.node_did.clone(),
                session_id: expected.session_id.clone(),
                requester_did: Some(expected.requester_did.clone()),
            };
            if crate::session::origin::verified_agent_new_creation_for_opening(
                &access,
                &target,
                &gents_protocol::session::SessionScope::from(source),
                &receipt.request_doc_id,
            ).await?.is_err() {
                return Ok(None);
            }
            Ok(Some(Observation::Receipt(Box::new(durable), receipt)))
        }
        .await;
        match observed {
            Ok(Some(Observation::Receipt(durable, receipt))) => {
                complete_new_child_relationships(node, lifecycle, &receipt).await;
                *lifecycle = *durable;
                return Ok(receipt);
            }
            Ok(Some(Observation::Terminal(state))) => {
                return Err(CommitError::ObservedTerminal { state });
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, tool_call_doc_id = %tool_doc_id, "unconfirmed child receipt observation failed")
            }
        }
        if let Err(error) = crate::request::watcher::wait_for_change_or_resubscribe(changes, || {
            gents_store::subscription_source::subscribe_collections(node, ["AgentToolCall"])
        })
        .await
        {
            tracing::warn!(%error, "unconfirmed child change subscription unavailable");
        }
    }
}

fn agent_new_create(plan: &Plan) -> Option<&gents_protocol::request_admission::AgentRequestCreate> {
    let create = match &plan.write {
        PlannedWrite::Request { create, .. } | PlannedWrite::Goal { create, .. } => create,
    };
    (create.input.session_creation
        == Some(gents_protocol::request_input::SessionCreationIntent::AgentNew))
    .then_some(create)
}

#[cfg(feature = "embedded-node")]
async fn complete_new_child_relationships<C>(
    _node: &Arc<EmbeddedNode>,
    lifecycle: &C,
    receipt: &SessionMessageReceipt,
) where
    C: SessionMessageCall,
{
    let access = match lifecycle.access() {
        Ok(access) => access,
        Err(error) => {
            tracing::warn!(request_doc_id = %receipt.request_doc_id, %error, "committed child relationships need recovery");
            return;
        }
    };
    if let Err(error) = crate::request::lifecycle::complete_client_request_relationships(
        &access,
        &receipt.request_doc_id,
    )
    .await
    {
        tracing::warn!(request_doc_id = %receipt.request_doc_id, %error, "committed child relationships need recovery");
    }
}

#[cfg(feature = "embedded-node")]
async fn commit_once<C>(
    _node: &std::sync::Arc<EmbeddedNode>,
    goals: &dyn SessionMessageGoals,
    cause: &SessionMessageCause,
    lifecycle: &mut C,
    plan: Plan,
    report_delivery: bool,
) -> std::result::Result<SessionMessageReceipt, CommitError>
where
    C: SessionMessageCall,
{
    let delivery = report_delivery.then(|| plan.delivery().as_str().to_owned());
    let tool_call_id = lifecycle.tool_call_id().to_owned();
    let receipt_for = move |enqueued: &gents_protocol::request_lifecycle::EnqueuedAgentRequest| {
        SessionMessageReceipt {
            ok: true,
            session_id: enqueued.session_id.clone(),
            request_id: enqueued.request_id.clone(),
            request_doc_id: enqueued.doc_id.clone(),
            tool_call_id: tool_call_id.clone(),
            delivery: delivery.clone(),
            await_mode: "background".to_owned(),
            status: "running".to_owned(),
        }
    };
    let binding = lifecycle.background_receipt_binding()?;
    let start = lifecycle.dispatch_start()?;
    let admission_guard = lifecycle.admission().await?;
    let (start, binding, plan, receipt_for, admission) =
        (&start, &binding, &plan, &receipt_for, &admission_guard);
    if lifecycle.actor().as_str() != cause.caller_agent_did
        || lifecycle.node_did() != cause.caller_node_did
        || lifecycle.session_id() != cause.caller_session_id
        || lifecycle.requester_did() != cause.caller_requester_did.as_deref()
        || lifecycle.request_doc_id() != Some(cause.caller_request_doc_id.as_str())
        || lifecycle.doc_id() != Some(cause.tool_call_doc_id.as_str())
        || lifecycle.tool_call_id() != cause.tool_call_id
    {
        return Err(
            anyhow::anyhow!("session-message cause differs from the accepted tool call").into(),
        );
    }
    let label = match &plan.write {
        PlannedWrite::Request { .. } => "session_message.commit_request",
        PlannedWrite::Goal { .. } => "session_message.commit_goal",
    };
    let (receipt, started_at, children) =
        lifecycle.access()?.transact_write_with_finality(
            label,
            move |txn| {
                Box::pin(async move {
                    let started_at = start_dispatch::<C>(txn, start, admission).await?;
                    let (enqueued, new_child) = if agent_new_create(plan).is_some() {
                        let (enqueued, create) = stage_agent_new_in_txn(txn, goals, cause, plan).await?;
                        (enqueued, Some(create))
                    } else {
                        (stage_planned_write_in_txn(txn, goals, cause, plan).await?, None)
                    };
                    let receipt = receipt_for(&enqueued);
                    let children = C::publish_background_receipt_in_txn(
                        txn,
                        binding,
                        &serde_json::to_string(&receipt).map_err(anyhow::Error::from)?,
                    )
                    .await?;
                    if let Some(create) = &new_child {
                        crate::session::finalize_agent_new_session_in_txn(
                            txn,
                            create,
                            create
                                .session_doc_id
                                .as_deref()
                                .context("new child lacks session binding")?,
                            &enqueued.doc_id,
                        )
                        .await?;
                    }
                    Ok::<_, CommitError>((receipt, started_at, children))
                })
            },
        )
        .await
    .map_err(|failure| {
        let post_commit_or_unknown = matches!(
            gents_store::config_client::TransactionFailure::config_client_error(&failure.error),
            Some(gents_store::config_client::ConfigClientError::CommittedRelationshipsIncomplete { .. }
                | gents_store::config_client::ConfigClientError::ClientAgentPublicationUnconfirmed(_))
        );
        if failure.unconfirmed || post_commit_or_unknown {
                CommitError::Unconfirmed(Box::new(failure.error))
            } else {
                failure.error
            }
        })?;
    drop(admission_guard);
    lifecycle.mark_started(started_at);
    gents_store::config_client::session_children::publish_session_children_with_access(
        &lifecycle.access()?,
        lifecycle.node_did(),
        lifecycle.actor(),
        lifecycle.session_id(),
        &children,
    )
    .await?;
    Ok(receipt)
}

async fn stage_agent_new_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    goals: &dyn SessionMessageGoals,
    cause: &SessionMessageCause,
    plan: &Plan,
) -> anyhow::Result<(
    gents_protocol::request_lifecycle::EnqueuedAgentRequest,
    gents_protocol::request_admission::AgentRequestCreate,
)> {
    let mut create = agent_new_create(plan)
        .context("new child plan is missing its request")?
        .clone();
    anyhow::ensure!(
        create.node_did == cause.caller_node_did && create.requester_did == cause.caller_agent_did,
        "new child is not authored by its local parent agent"
    );
    let session_doc = crate::session::stage_agent_new_session_in_txn(txn, &create).await?;
    create.admission = gents_protocol::request_admission::AgentRequestAdmissionRecord::client(
        &cause.caller_agent_did,
    );
    crate::request::lifecycle::bind_client_targets_in_txn(txn, &mut create).await?;
    anyhow::ensure!(
        create.session_doc_id.as_deref() == Some(session_doc.as_str()),
        "new child session binding changed before signing"
    );
    let signer = txn
        .managed_agent_signer()
        .context("session creation requires a managed Agent signer")?;
    anyhow::ensure!(
        signer.did() == cause.caller_agent_did,
        "session creation signer differs from caller"
    );
    crate::request::admission::sign_agent_request_create(&signer, &mut create).await?;
    ensure_planned_hop_current(txn, &create).await?;
    let enqueued = match &plan.write {
        PlannedWrite::Request { .. } => {
            let doc_id = crate::request::lifecycle::stage_pending_child_request_in_txn(
                txn,
                &create,
                &session_doc,
                create
                    .agent_doc_id
                    .as_deref()
                    .context("new child lacks Agent binding")?,
            )
            .await?;
            gents_protocol::request_lifecycle::EnqueuedAgentRequest {
                doc_id,
                request_id: create.request_id.clone(),
                session_id: create.session_id.clone(),
            }
        }
        PlannedWrite::Goal {
            objective,
            token_budget,
            limits,
            ..
        } => {
            goals
                .stage_goal_backed_request_in_txn(txn, objective, *token_budget, *limits, &create)
                .await?
        }
    };
    Ok((enqueued, create))
}

/// Create the planned request, or stage the Goal with it, in the caller's
/// transaction. It writes no tool row.
pub async fn stage_planned_write_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    goals: &dyn SessionMessageGoals,
    cause: &SessionMessageCause,
    plan: &Plan,
) -> std::result::Result<gents_protocol::request_lifecycle::EnqueuedAgentRequest, CommitError> {
    if plan.interrupt_before_publish {
        let create = match &plan.write {
            PlannedWrite::Request { create, .. } | PlannedWrite::Goal { create, .. } => create,
        };
        crate::request::interrupt::interrupt_session_in_txn(
            txn,
            &create.session_id,
            &create.node_did,
            Some(create.requester_did.as_str()),
        )
        .await?
        .map_err(anyhow::Error::from)?;
    }
    match &plan.write {
        PlannedWrite::Request { create, .. } => {
            let (create, doc_id) = async {
                anyhow::ensure!(
                    create.node_did == cause.caller_node_did
                        && create.requester_did == cause.caller_agent_did,
                    "session message must be authored by its local calling Agent"
                );
                let signer = txn
                    .managed_agent_signer()
                    .context("session message requires the held calling Agent")?;
                anyhow::ensure!(
                    signer.did() == cause.caller_agent_did,
                    "session message signer differs from caller"
                );
                let mut create = create.clone();
                let job_session = if create.input.session_creation
                    == Some(gents_protocol::request_input::SessionCreationIntent::PluginJob)
                {
                    Some(crate::session::stage_plugin_job_session_in_txn(txn, &create).await?)
                } else {
                    None
                };
                create.admission =
                    gents_protocol::request_admission::AgentRequestAdmissionRecord::client(
                        &cause.caller_agent_did,
                    );
                crate::request::lifecycle::bind_client_targets_in_txn(txn, &mut create).await?;
                crate::request::admission::sign_agent_request_create(&signer, &mut create).await?;
                ensure_planned_hop_current(txn, &create).await?;
                let session = create
                    .session_doc_id
                    .as_deref()
                    .context("session message lacks a visible session")?;
                let agent = create
                    .agent_doc_id
                    .as_deref()
                    .context("session message lacks a visible Agent")?;
                let doc_id = crate::request::lifecycle::stage_client_request_in_txn(
                    txn, &create, session, agent,
                )
                .await?;
                if let Some(session_doc) = job_session {
                    anyhow::ensure!(session == session_doc, "job child session binding changed");
                    crate::session::finalize_plugin_job_session_in_txn(
                        txn,
                        &create,
                        &session_doc,
                        &doc_id,
                    )
                    .await?;
                }
                let rendered = {
                    use gents_protocol::document_query::{
                        fields::agent_request as fields, Filter, Query, Selection,
                    };
                    Query::select(Selection::owned(
                        gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
                    ))
                    .filter(Filter::eq(fields::DOC_ID, &doc_id))
                    .limit(2)
                    .render()
                };
                let response = txn.run(&rendered).await?;
                let [row] = response["data"]["AgentRequest"]
                    .as_array()
                    .context("session message observation unavailable")?
                    .as_slice()
                else {
                    anyhow::bail!("session message observation ambiguous")
                };
                let row: gents_protocol::row::AgentRequestRow =
                    serde_json::from_value(row.clone())?;
                let source = crate::session::origin::verified_agent_source(txn, &row)
                    .await?
                    .context("session message source is unavailable")?;
                anyhow::ensure!(
                    source.node_did == cause.caller_node_did
                        && source.session_id == cause.caller_session_id
                        && source.requester_did == cause.caller_requester_did,
                    "session message source differs from the accepted call"
                );
                Ok::<_, anyhow::Error>((create, doc_id))
            }
            .await?;
            if let Some(expected_head) = &plan.steer_head {
                validate_steer_in_txn(txn, &create, &doc_id, expected_head.as_deref()).await??;
            }
            Ok(gents_protocol::request_lifecycle::EnqueuedAgentRequest {
                doc_id,
                request_id: create.request_id.clone(),
                session_id: create.session_id.clone(),
            })
        }
        PlannedWrite::Goal {
            create,
            objective,
            token_budget,
            limits,
        } => {
            ensure_planned_hop_current(txn, create).await?;
            let enqueued = goals
                .stage_goal_backed_request_in_txn(txn, objective, *token_budget, *limits, create)
                .await?;
            if let Some(expected_head) = &plan.steer_head {
                validate_steer_in_txn(txn, create, &enqueued.doc_id, expected_head.as_deref())
                    .await??;
            }
            Ok(enqueued)
        }
    }
}

async fn validate_steer_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    create: &gents_protocol::request_admission::AgentRequestCreate,
    candidate_doc_id: &str,
    expected_head: Option<&str>,
) -> Result<std::result::Result<(), crate::request::lifecycle::queue::SteerAdmissionRefusal>> {
    let rendered = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, filed_under_session, Filter, Query, Selection,
        };
        Query::select(
            Selection::owned(gents_protocol::request_admission::SIGNED_REQUEST_FIELDS)
                .field(fields::EXECUTION_LEASE_SECS),
        )
        .filter(Filter::eq(fields::NODE_DID, &create.node_did))
        .filter(Filter::eq(fields::SESSION_ID, &create.session_id))
        .filter(filed_under_session(&create.node_did, &create.session_id))
        .filter(Filter::eq(fields::PURPOSE, "normal"))
        .filter(Filter::any_of(
            fields::LIFECYCLE_STATE,
            RequestLifecycleState::unsettled_execution().map(RequestLifecycleState::as_str),
        ))
        .limit(2)
        .render()
    };
    let response = txn.run(&rendered).await?;
    let rows: Vec<gents_protocol::row::AgentRequestRow> =
        serde_json::from_value(response["data"]["AgentRequest"].clone())?;
    anyhow::ensure!(
        rows.len() <= 1,
        "multiple active requests in target session"
    );
    anyhow::ensure!(
        rows.first().and_then(|row| row.doc_id.as_deref()) == expected_head,
        "the target session changed while the steer was planned"
    );
    let Some(row) = rows.into_iter().next() else {
        return Ok(Ok(()));
    };
    let head = gents_protocol::row::AgentRequest::try_from(row)?;
    let pending = crate::request::lifecycle::queue::pending_with_new_candidate_in_txn(
        txn,
        &create.node_did,
        &create.session_id,
        candidate_doc_id,
    )
    .await?;
    Ok(crate::request::lifecycle::queue::steer_reachable(
        &head,
        pending,
        candidate_doc_id,
        chrono::Utc::now(),
    ))
}

async fn ensure_planned_hop_current(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> Result<()> {
    let current =
        crate::session::load_session_current_hop_in_txn(txn, &create.node_did, &create.session_id)
            .await?;
    anyhow::ensure!(
        create.request_hop >= current,
        "the target session moved to hop {current} while this message was planned"
    );
    Ok(())
}

#[cfg(feature = "embedded-node")]
async fn start_dispatch<C>(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    start: &C::DispatchStart,
    admission: &C::Admission,
) -> Result<chrono::DateTime<chrono::Utc>>
where
    C: SessionMessageCall,
{
    C::start_running_in_txn(txn, start, admission)
        .await?
        .context("session-message row was altered or is no longer pending")
}

#[cfg(feature = "embedded-node")]
pub async fn load_receipt<C>(
    access: &gents_store::config_client::ConfigAccess,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Option<SessionMessageReceipt>>
where
    C: SessionMessageCall,
{
    let Some(text) = C::load_result_text(
        access,
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?
    else {
        return Ok(None);
    };
    Ok(serde_json::from_str::<SessionMessageReceipt>(&text)
        .ok()
        .filter(|receipt| receipt.ok))
}
