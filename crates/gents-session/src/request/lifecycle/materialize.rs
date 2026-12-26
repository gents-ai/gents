use super::*;
use anyhow::Context;
use gents_protocol::request_lifecycle::{
    EnqueuedAgentRequest, SessionMessageCause, SessionMessageTarget,
};

/// A pending fire or EventGroup state persisted before the upgrade can still
/// name a retired graph trigger as its cause; such a request is never created.
pub fn refuse_retired_reserved_cause(
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> Result<()> {
    if let Some(id) = create
        .caused_by_trigger_id
        .as_deref()
        .filter(|id| gents_protocol::canonical::is_retired_reserved_id(id))
    {
        anyhow::bail!("trigger {id} belongs to a retired graph revision; it no longer runs");
    }
    Ok(())
}

fn validate_trigger_lineage(
    trigger_lineage: &TriggerLineage,
    trigger_doc_id: Option<&str>,
) -> Result<()> {
    validate_trigger_provenance(trigger_lineage)?;
    let trigger_kind = trigger_lineage
        .trigger_kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let trigger_doc_id = trigger_doc_id.map(str::trim);
    match (trigger_kind, trigger_doc_id) {
        (Some("event" | "schedule"), Some(value)) if !value.is_empty() => {}
        (Some("event" | "schedule"), _) => {
            anyhow::bail!("Automated trigger lineage requires trigger_doc_id")
        }
        (_, Some(_)) => anyhow::bail!("Only automated trigger lineage may carry trigger_doc_id"),
        _ => {}
    }
    Ok(())
}

/// Why a fire's provenance is refused before its request is written.
#[derive(Debug, thiserror::Error)]
pub enum TriggerProvenanceRefusal {
    #[error("Event trigger lineage requires source_doc_id")]
    EventWithoutSource,
    #[error("Only Event trigger lineage may carry source_doc_id")]
    SourceWithoutEvent,
}

fn validate_trigger_provenance(
    trigger_lineage: &TriggerLineage,
) -> Result<(), TriggerProvenanceRefusal> {
    let trigger_kind = trigger_lineage
        .trigger_kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let source_doc_id = trigger_lineage.source_doc_id.as_deref().map(str::trim);
    match (trigger_kind, source_doc_id) {
        (Some("event"), Some(value)) if !value.is_empty() => {}
        (Some("event"), _) => return Err(TriggerProvenanceRefusal::EventWithoutSource),
        (_, Some(_)) => return Err(TriggerProvenanceRefusal::SourceWithoutEvent),
        _ => {}
    }
    Ok(())
}

/// A pending request's target, prompt and provenance; the caller supplies
/// its request, session and retry identities alongside.
pub struct PendingAgentRequest<'a> {
    pub node_did: &'a str,
    pub agent_did: &'a str,
    pub content: &'a str,
    pub execution_origin: ExecutionOrigin,
    pub trigger_lineage: TriggerLineage,
    pub conversation_title: Option<&'a str>,
    pub workspace_lineage: Option<&'a WorkspaceLineage>,
    pub requester_did: Option<&'a str>,
    pub trigger_doc_id: Option<&'a str>,
}

#[cfg(feature = "embedded-node")]
pub async fn write_pending_agent_request_with_lineage_workspace_and_conversation_title(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: ::identity::Did,
    pending: PendingAgentRequest<'_>,
    request_id: Option<&str>,
    session_id: Option<&str>,
    identity: &dyn gents_store::identity::NodeIdentity,
) -> Result<EnqueuedAgentRequest> {
    write_pending_agent_request_with_identity(
        node,
        actor,
        pending,
        PendingRequestIdentity {
            request_id,
            session_id,
            retry_key: None,
        },
        Some(identity),
    )
    .await
    .map(|written| written.request)
}

/// The identities a pending request is written under. A `retry_key` makes the
/// write idempotent: a request already holding it is returned instead.
#[derive(Debug, Clone, Copy, Default)]
pub struct PendingRequestIdentity<'a> {
    pub request_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub retry_key: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct WrittenPendingRequest {
    pub request: EnqueuedAgentRequest,
    /// The request already existed under the retry key; nothing was written.
    pub replayed: bool,
}

#[cfg(feature = "embedded-node")]
pub async fn write_pending_agent_request_with_identity(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: ::identity::Did,
    pending: PendingAgentRequest<'_>,
    ids: PendingRequestIdentity<'_>,
    identity: Option<&dyn gents_store::identity::NodeIdentity>,
) -> Result<WrittenPendingRequest> {
    let fresh = |id: Option<&str>| {
        id.map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
    };
    let request_id = fresh(ids.request_id);
    let session_id = fresh(ids.session_id);
    let spec = pending_agent_request_spec(pending, &request_id, &session_id, ids.retry_key)?;
    let identity = identity.context("request materialization requires a managed Agent identity")?;
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        actor,
        identity,
    )?;
    let create = build_signed_request(spec, RequestSigner::Identity(identity)).await?;
    refuse_retired_reserved_cause(&create)?;
    let (doc_id, replayed) = access
        .transact_write("lifecycle.materialize_pending", |txn| {
            let create = &create;
            Box::pin(async move {
                if let Some(retry_key) = create.retry_key.as_deref() {
                    if let Some(doc_id) =
                        request_by_retry_key_in_txn(txn, retry_key, create).await?
                    {
                        return Ok((doc_id, true));
                    }
                }
                super::runtime_publication::publish(txn, create)
                    .await
                    .map(|doc_id| (doc_id, false))
                    .map_err(anyhow::Error::from)
            })
        })
        .await?;

    Ok(WrittenPendingRequest {
        request: EnqueuedAgentRequest {
            doc_id,
            request_id,
            session_id,
        },
        replayed,
    })
}

/// The request already holding `retry_key`, which must be the one `create`
/// describes. `retry_key` is a unique key, so this read is validated at commit
/// like a read by id, and a concurrent insert of the key aborts the writer
/// that commits second.
async fn request_by_retry_key_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    retry_key: &str,
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> Result<Option<String>> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    let rendered = Query::select(
        Selection::doc_id()
            .field(fields::REQUEST_ID)
            .field(fields::SESSION_ID),
    )
    .filter(Filter::eq(fields::RETRY_KEY, retry_key))
    .limit(2)
    .render();
    let response = txn.run(&rendered).await?;
    let rows = response
        .pointer("/data/AgentRequest")
        .and_then(serde_json::Value::as_array)
        .context("retry key lookup omitted request rows")?;
    anyhow::ensure!(rows.len() <= 1, "request retry key is not unique");
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    anyhow::ensure!(
        row["request_id"].as_str() == Some(create.request_id.as_str())
            && row["session_id"].as_str() == Some(create.session_id.as_str()),
        "request retry key {retry_key} names another request"
    );
    row["_docID"]
        .as_str()
        .map(|doc_id| Some(doc_id.to_owned()))
        .context("retry key lookup returned a request without _docID")
}

pub fn pending_agent_request_spec(
    pending: PendingAgentRequest<'_>,
    request_id: &str,
    session_id: &str,
    retry_key: Option<&str>,
) -> Result<RequestSpec> {
    let PendingAgentRequest {
        node_did,
        agent_did,
        content,
        execution_origin,
        trigger_lineage,
        conversation_title,
        workspace_lineage,
        requester_did,
        trigger_doc_id,
    } = pending;
    validate_trigger_lineage(&trigger_lineage, trigger_doc_id)?;
    if trigger_lineage.trigger_kind.as_deref() == Some("manual")
        && trigger_lineage.trigger_id.is_some()
    {
        anyhow::bail!("Manual trigger enqueue must not carry trigger_id");
    }
    if let Some(workspace) = workspace_lineage {
        workspace.require_authority_if_workspace_id()?;
    }

    let request_id = request_id.trim();
    let session_id = session_id.trim();
    anyhow::ensure!(!request_id.is_empty(), "request_id must be non-empty");
    anyhow::ensure!(!session_id.is_empty(), "session_id must be non-empty");
    let retry_key = retry_key.map(str::trim);
    anyhow::ensure!(
        retry_key.is_none_or(|value| !value.is_empty()),
        "retry_key must be non-empty when supplied"
    );
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let prompt_selection = gents_documents::skills::prompt_slash_skill_selection(content);
    let content = prompt_selection.prompt.as_str();
    let initial_lifecycle_state = if workspace_lineage.is_some_and(WorkspaceLineage::is_bound) {
        RequestLifecycleState::WorkspaceBindingPending
    } else {
        RequestLifecycleState::Pending
    };
    let conversation_title = conversation_title.and_then(|title| {
        let title = title.trim();
        (!title.is_empty()).then(|| title.to_string())
    });
    let input = gents_protocol::request_input::RequestInput {
        selected_skill_ids: prompt_selection.selected_skill_ids,
        initial_title: conversation_title.map(|text| gents_protocol::session::SessionTitle {
            text,
            source: gents_protocol::session::SessionTitleSource::Placeholder,
        }),
        ..Default::default()
    };
    let admission = match trigger_lineage.trigger_kind.as_deref() {
        Some("manual") | None => {
            gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(agent_did)
        }
        Some("event" | "schedule") => {
            let source = trigger_lineage.trigger_id.as_deref().ok_or_else(|| {
                anyhow::anyhow!("runtime trigger request requires a durable trigger id")
            })?;
            gents_protocol::request_admission::AgentRequestAdmissionRecord::runtime_automated_trigger(
                agent_did, source,
            )
        }
        Some(kind) => anyhow::bail!("unsupported runtime request trigger kind {kind}"),
    };
    let identity = RequestIdentity {
        requester_did: requester_did.map(str::to_owned),
        request_id: request_id.to_string(),
        node_did: node_did.to_string(),
        agent_did: agent_did.to_string(),
        session_id: session_id.to_string(),
        content: content.to_string(),
        execution_origin,
        created_at: now,
    };
    let spec = RequestSpec {
        initial_lifecycle_state,
        trigger_lineage,
        trigger_doc_id: trigger_doc_id.map(str::to_owned),
        workspace: workspace_lineage.cloned(),
        input,
        retry_key: retry_key.map(str::to_owned),
        ..RequestSpec::new(
            gents_protocol::request_admission::RequestPurpose::Normal,
            identity,
            admission,
        )
    };
    Ok(spec)
}

pub struct RequestIdentity {
    pub requester_did: Option<String>,
    pub request_id: String,
    pub node_did: String,
    pub agent_did: String,
    pub session_id: String,
    pub content: String,
    pub execution_origin: ExecutionOrigin,
    pub created_at: String,
}

#[derive(Default)]
pub struct ParentLink {
    pub depth: u32,
    pub parent_request_id: String,
    pub parent_request_doc_id: String,
    pub parent_tool_call_id: Option<String>,
    pub parent_tool_call_doc_id: Option<String>,
}

pub struct RetryLink {
    pub parent_request_id: Option<String>,
    pub parent_request_doc_id: Option<String>,
    pub root_request_id: String,
    pub retry_count: i64,
}

pub struct RequestSpec {
    pub purpose: gents_protocol::request_admission::RequestPurpose,
    pub identity: RequestIdentity,
    pub admission: gents_protocol::request_admission::AgentRequestAdmissionRecord,
    pub initial_lifecycle_state: RequestLifecycleState,
    pub trigger_lineage: TriggerLineage,
    pub trigger_doc_id: Option<String>,
    pub workspace: Option<WorkspaceLineage>,
    pub parent: Option<ParentLink>,
    pub retry: Option<RetryLink>,
    pub input: gents_protocol::request_input::RequestInput,
    pub retry_key: Option<String>,
    pub valid_until: Option<String>,
}

impl RequestSpec {
    pub fn new(
        purpose: gents_protocol::request_admission::RequestPurpose,
        identity: RequestIdentity,
        admission: gents_protocol::request_admission::AgentRequestAdmissionRecord,
    ) -> Self {
        Self {
            purpose,
            identity,
            admission,
            initial_lifecycle_state: RequestLifecycleState::Pending,
            trigger_lineage: TriggerLineage::default(),
            trigger_doc_id: None,
            workspace: None,
            parent: None,
            retry: None,
            input: Default::default(),
            retry_key: None,
            valid_until: None,
        }
    }
}

pub enum RequestSigner<'a> {
    RegisteredTarget,
    Identity(&'a dyn gents_store::identity::NodeIdentity),
}

pub fn build_request(
    spec: RequestSpec,
) -> Result<gents_protocol::request_admission::AgentRequestCreate> {
    let RequestSpec {
        purpose,
        identity,
        admission,
        initial_lifecycle_state,
        trigger_lineage,
        trigger_doc_id,
        workspace,
        parent,
        retry,
        input,
        retry_key,
        valid_until,
    } = spec;

    let request_id = identity.request_id.clone();
    let acting_agent = identity.agent_did.clone();

    let mut create = gents_protocol::request_admission::AgentRequestCreate::base(
        purpose,
        identity.request_id,
        gents_protocol::request_admission::RequestScope::new(
            identity.node_did,
            identity.requester_did.unwrap_or(acting_agent),
            identity.agent_did,
            identity.session_id,
        ),
        identity.content,
        identity.execution_origin.as_str(),
        identity.created_at,
        admission,
    );

    create.initial_lifecycle_state = initial_lifecycle_state;
    create.input = input;
    create.retry_key = retry_key;
    create.valid_until = valid_until;

    create.caused_by_trigger_id = trigger_lineage.trigger_id;
    create.caused_by_trigger_kind = trigger_lineage.trigger_kind;
    create.caused_by_trigger_doc_id = trigger_doc_id;
    create.caused_by_source_doc_id = trigger_lineage.source_doc_id;
    create.caused_by_correlation = trigger_lineage.correlation;
    create.caused_by_trigger_context = trigger_lineage.trigger_context;

    if let Some(workspace) = workspace {
        create.workspace_id = workspace.workspace_id;
        create.workspace_owner_node_did = workspace.workspace_owner_node_did;
        create.workspace_authority = workspace.workspace_authority;
        create.workspace_seal_hash = workspace.workspace_seal_hash;
    }

    create.request_hop = parent.as_ref().map_or(0, |link| link.depth);
    if let Some(link) = parent {
        create.caused_by_parent_request_id = Some(link.parent_request_id);
        create.caused_by_parent_request_doc_id = Some(link.parent_request_doc_id);
        create.caused_by_parent_tool_call_id = link.parent_tool_call_id;
        create.caused_by_parent_tool_call_doc_id = link.parent_tool_call_doc_id;
    }

    create.retry_root_request = Some(
        retry
            .as_ref()
            .map_or_else(|| request_id.clone(), |link| link.root_request_id.clone()),
    );
    create.retry_count = retry.as_ref().map_or(0, |link| link.retry_count);
    if let Some(link) = retry {
        create.retry_parent_request = link.parent_request_id;
        create.retry_parent_request_doc_id = link.parent_request_doc_id;
    }

    Ok(create)
}

pub async fn sign_request(
    create: &mut gents_protocol::request_admission::AgentRequestCreate,
    signer: RequestSigner<'_>,
) -> Result<()> {
    match signer {
        RequestSigner::RegisteredTarget => {
            crate::request::admission::sign_agent_request_create_as_registered_target(create)
                .await?;
        }
        RequestSigner::Identity(identity) => {
            crate::request::admission::sign_agent_request_create(identity, create).await?;
        }
    }
    Ok(())
}

pub async fn build_signed_request(
    spec: RequestSpec,
    signer: RequestSigner<'_>,
) -> Result<gents_protocol::request_admission::AgentRequestCreate> {
    let mut create = build_request(spec)?;
    sign_request(&mut create, signer).await?;
    Ok(create)
}

/// A review exists only while its caller is waiting. Its finite validity lets
/// the preclaim owner settle abandoned work without replaying provider calls.
#[cfg(feature = "embedded-node")]
pub async fn write_pending_auxiliary_request(
    node: &std::sync::Arc<EmbeddedNode>,
    parent: &AgentRequest,
    purpose: gents_protocol::request_admission::RequestPurpose,
    content: String,
    valid_until: Option<String>,
    signer: &gents_store::identity::ManagedAgentSigner,
) -> Result<AgentRequest> {
    use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
    anyhow::ensure!(
        parent.purpose == RequestPurpose::Normal && purpose.is_auxiliary(),
        "auxiliary requests require an ordinary parent"
    );
    anyhow::ensure!(
        purpose != RequestPurpose::AccessReview || valid_until.is_some(),
        "access review requires finite validity"
    );
    let identity = RequestIdentity {
        request_id: uuid::Uuid::new_v4().to_string(),
        node_did: parent.node_did.clone(),
        requester_did: Some(parent.agent_did.clone()),
        agent_did: parent.agent_did.clone(),
        session_id: parent.session_id.clone(),
        content,
        execution_origin: ExecutionOrigin::Interactive,
        created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    };
    let admission =
        AgentRequestAdmissionRecord::runtime_local_control(&parent.agent_did, &parent.request_id);
    let spec = RequestSpec {
        valid_until,
        parent: Some(ParentLink {
            parent_request_id: parent.request_id.clone(),
            parent_request_doc_id: parent.doc_id.clone(),
            ..Default::default()
        }),
        ..RequestSpec::new(purpose, identity, admission)
    };
    anyhow::ensure!(
        signer.did() == parent.agent_did,
        "auxiliary signer differs from parent Agent"
    );
    let create = build_signed_request(spec, RequestSigner::Identity(signer)).await?;
    let access = gents_store::config_client::ConfigAccess::local_with_agent_signer(
        node.clone(),
        identity::Did::new(parent.agent_did.clone())?,
        signer.clone(),
    )?;
    access
        .transact_write("lifecycle.materialize_auxiliary", |txn| {
            let create = &create;
            Box::pin(async move {
                let doc = super::runtime_publication::publish(txn, create).await?;
                let response = txn
                    .execute(&format!(
                        "{{ AgentRequest(docIDs: [\"{}\"]) {{ {} }} }}",
                        escape_graphql_string(&doc),
                        gents_protocol::row::AGENT_REQUEST_FIELDS,
                    ))
                    .await?;
                let rows: Vec<gents_protocol::row::AgentRequestRow> =
                    serde_json::from_value(response["data"]["AgentRequest"].clone())?;
                let [row] = rows.as_slice() else {
                    anyhow::bail!("auxiliary publication omitted its request")
                };
                Ok(AgentRequest::try_from(row.clone())?)
            })
        })
        .await
}

/// A same-node session message is signed by the operator's own DID, so this
/// line is how the target model tells another agent's text from its operator's.
pub fn session_message_sender_header(cause: &SessionMessageCause, at: &str) -> String {
    super::session_message_presentation::sender_header(
        &cause.caller_node_did,
        &cause.caller_agent_did,
        &cause.caller_session_id,
        &cause.caller_request_id,
        at,
    )
}

/// The request a session message opens in its target session.
pub struct SessionMessageRequest<'a> {
    pub content: &'a str,
    pub title: Option<&'a str>,
    pub request_id: &'a str,
    pub retry_key: Option<String>,
    pub hop: u32,
    pub input: gents_protocol::request_input::RequestInput,
}

pub async fn build_session_message_request(
    cause: &SessionMessageCause,
    target: &SessionMessageTarget,
    message: SessionMessageRequest<'_>,
    signer: &gents_store::identity::ManagedAgentSigner,
) -> Result<gents_protocol::request_admission::AgentRequestCreate> {
    let SessionMessageRequest {
        content,
        title,
        request_id,
        retry_key,
        hop,
        mut input,
    } = message;
    use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
    anyhow::ensure!(
        !cause.caller_request_id.trim().is_empty()
            && !cause.caller_request_doc_id.trim().is_empty()
            && !cause.tool_call_id.trim().is_empty()
            && !cause.tool_call_doc_id.trim().is_empty(),
        "session-message lineage requires the full calling request and tool call edge"
    );
    let prompt_selection = gents_documents::skills::prompt_slash_skill_selection(content);
    let admission = if target.node_did == cause.caller_node_did {
        AgentRequestAdmissionRecord::local_self(&cause.caller_agent_did)
    } else {
        AgentRequestAdmissionRecord::peer(&cause.caller_agent_did)
    };
    let created_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let identity = RequestIdentity {
        requester_did: Some(cause.caller_agent_did.clone()),
        request_id: request_id.to_owned(),
        node_did: target.node_did.clone(),
        agent_did: target.agent_did.clone(),
        session_id: target.session_id.clone(),
        content: format!(
            "{}\n\n{}",
            session_message_sender_header(cause, &created_at),
            prompt_selection.prompt
        ),
        execution_origin: ExecutionOrigin::Interactive,
        created_at,
    };
    input.started_by = Some(gents_protocol::session::SessionReference {
        node_did: cause.caller_node_did.clone(),
        session_id: cause.caller_session_id.clone(),
        requester_did: cause.caller_requester_did.clone(),
    });
    input.selected_skill_ids = prompt_selection.selected_skill_ids;
    input.initial_title = title
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(|text| gents_protocol::session::SessionTitle {
            text: text.to_owned(),
            source: gents_protocol::session::SessionTitleSource::Task,
        });
    let spec = RequestSpec {
        trigger_lineage: TriggerLineage {
            correlation: cause.correlation.clone(),
            ..Default::default()
        },
        parent: Some(ParentLink {
            depth: hop,
            parent_request_id: cause.caller_request_id.clone(),
            parent_request_doc_id: cause.caller_request_doc_id.clone(),
            parent_tool_call_id: Some(cause.tool_call_id.clone()),
            parent_tool_call_doc_id: Some(cause.tool_call_doc_id.clone()),
        }),
        input,
        retry_key,
        ..RequestSpec::new(RequestPurpose::Normal, identity, admission)
    };
    anyhow::ensure!(
        signer.did() == cause.caller_agent_did,
        "session-message signer differs from caller"
    );
    build_signed_request(spec, RequestSigner::Identity(signer)).await
}

#[cfg(feature = "embedded-node")]
pub async fn activate_workspace_bound_request_with_identity(
    node: &std::sync::Arc<EmbeddedNode>,
    request_doc_id: &str,
    actor: identity::Did,
    identity: Option<&dyn gents_store::identity::NodeIdentity>,
) -> Result<()> {
    let access = gents_store::config_client::ConfigAccess::local_with_optional_agent_signer(
        node.clone(),
        actor,
        identity.and_then(|identity| identity.managed_agent_signer()),
    )?;
    let transition = RequestLifecycleState::WorkspaceBindingPending
        .transition_to(RequestLifecycleState::Pending)?;
    let mutation = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, Filter, Input, Update,
        };
        Update::doc(
            request_doc_id,
            Input::new().set(fields::LIFECYCLE_STATE, transition.to().as_str()),
        )
        .filter(Filter::eq(fields::DOC_ID, request_doc_id).and(Filter::eq(
            fields::LIFECYCLE_STATE,
            transition.from().as_str(),
        )))
        .render()
    };
    let response = access
        .write_rendered("lifecycle.activate_workspace_bound", &mutation)
        .await?;
    let response: defra_node::QueryResponse = serde_json::from_value(response)?;
    if gents_store::graphql::single_mutation_document(&response, "update_AgentRequest")?.is_none() {
        let query = {
            use gents_protocol::document_query::{
                fields::agent_request as fields, Filter, Query, Selection,
            };
            Query::select(
                Selection::new()
                    .field(fields::REQUEST_ID)
                    .field(fields::LIFECYCLE_STATE)
                    .field(fields::WORKSPACE_ID),
            )
            .filter(Filter::eq(fields::DOC_ID, request_doc_id))
            .limit(1)
            .render()
        };
        let response = serde_json::from_value(access.read(&query).await?)?;
        let row = gents_store::graphql::first_row::<gents_protocol::row::AgentRequestRow>(
            &response,
            "AgentRequest",
        )?;
        let activation_already_visible = row.is_some_and(|row| {
            row.workspace_id
                .as_deref()
                .is_some_and(|workspace_id| !workspace_id.trim().is_empty())
                && row.lifecycle_state != Some(RequestLifecycleState::WorkspaceBindingPending)
        });
        if activation_already_visible {
            return Ok(());
        }
        anyhow::bail!(
            "workspace-bound AgentRequest {request_doc_id} was not staged for activation"
        );
    }
    Ok(())
}

/// How a materialized request runs: its deadline, its origin, the backend it
/// is bound to and the operator tool root that bounds its working directory.
pub struct ExecutionBinding {
    pub deadline_duration_secs: u64,
    pub execution_origin: ExecutionOrigin,
    pub backend_id: String,
    pub operator_tool_root: Option<std::path::PathBuf>,
}

#[cfg(feature = "embedded-node")]
impl RequestLifecycle {
    pub fn set_execution_lease_duration(&mut self, duration: std::time::Duration) {
        assert_eq!(
            self.state,
            LocalLifecycleState::Pending,
            "execution lease duration must be configured before claim"
        );
        self.execution_lease_duration_secs = duration.as_secs().max(1);
    }

    pub fn new_with_node_did(
        node: Arc<EmbeddedNode>,
        request: AgentRequest,
        deadline_duration_secs: u64,
    ) -> Self {
        Self::new_with_execution_binding(
            node,
            request,
            deadline_duration_secs,
            ExecutionOrigin::Interactive,
            "",
        )
    }

    pub fn new_with_execution_binding(
        node: Arc<EmbeddedNode>,
        request: AgentRequest,
        deadline_duration_secs: u64,
        execution_origin: ExecutionOrigin,
        backend_id: impl Into<String>,
    ) -> Self {
        let agent_did = request.agent_did.clone();
        Self {
            node,
            agent_did,
            agent_signer: None,
            execution_origin,
            backend_id: backend_id.into(),
            failure_reason: None,
            request,
            request_commit_cid: None,
            deadline_duration_secs,
            configured_max_total_tokens: None,
            configured_max_turns: None,
            configured_max_request_retries:
                gents_documents::inference_defaults::DEFAULT_REQUEST_MAX_RETRIES,
            retry_budget_pin_writer: None,
            claimed_deadline_at: None,
            background_completion_input_through_sequence: None,
            state: LocalLifecycleState::Pending,
            valid_until_at_claim: None,
            execution_lease: None,
            renewal_task: None,
            client_claim_admission: None,
            steering_admission: None,
            fold_admitted: Vec::new(),
            folded_selection: Vec::new(),
            natural_finish_allowed: false,
            resumed_from_backend: false,
            end_reason: None,
            executed_inference: None,
            execution_lease_duration_secs:
                gents_documents::inference_defaults::DEFAULT_STREAM_LIVENESS_TIMEOUT_SECS,
        }
    }

    pub async fn materialize_claimed_with_execution_binding(
        node: Arc<EmbeddedNode>,
        agent_did: &str,
        identity: Arc<dyn gents_store::identity::NodeIdentity>,
        agent_identity: Arc<dyn gents_store::identity::NodeIdentity>,
        content: &str,
        binding: ExecutionBinding,
        trigger_lineage: TriggerLineage,
    ) -> Result<Self> {
        let mut lifecycle = Self::materialize_pending_with_execution_binding(
            node,
            agent_did,
            identity,
            content,
            binding,
            trigger_lineage,
            Some(agent_identity),
        )
        .await?;
        match lifecycle.claim_with_identity().await? {
            ClaimOutcome::Claimed => Ok(lifecycle),
            outcome => {
                anyhow::bail!("newly materialized signed AgentRequest was not claimed: {outcome:?}")
            }
        }
    }

    pub async fn materialize_pending_with_execution_binding(
        node: Arc<EmbeddedNode>,
        agent_did: &str,
        identity: Arc<dyn gents_store::identity::NodeIdentity>,
        content: &str,
        binding: ExecutionBinding,
        trigger_lineage: TriggerLineage,
        managed_identity: Option<Arc<dyn gents_store::identity::NodeIdentity>>,
    ) -> Result<Self> {
        let ExecutionBinding {
            deadline_duration_secs,
            execution_origin,
            backend_id,
            operator_tool_root,
        } = binding;
        let node_did = identity.did().to_string();
        let agent_did = agent_did.to_string();
        let request_id = uuid::Uuid::new_v4().to_string();
        let session_id = uuid::Uuid::new_v4().to_string();
        validate_trigger_provenance(&trigger_lineage)?;
        let created_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let admission =
            gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(&agent_did);
        let request_identity = RequestIdentity {
            requester_did: None,
            request_id: request_id.clone(),
            node_did: node_did.clone(),
            agent_did: agent_did.clone(),
            session_id: session_id.clone(),
            content: content.to_string(),
            execution_origin,
            created_at: created_at.clone(),
        };
        let spec = RequestSpec {
            trigger_lineage,
            ..RequestSpec::new(
                gents_protocol::request_admission::RequestPurpose::Normal,
                request_identity,
                admission,
            )
        };
        let actor = identity::Did::new(agent_did.clone())?;
        let identity = managed_identity
            .as_ref()
            .context("request materialization requires a managed Agent identity")?;
        let access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            actor,
            identity.as_ref(),
        )?;
        let signer = RequestSigner::Identity(identity.as_ref());
        let create = super::client::build_signed_client_request(&access, spec, signer).await?;
        super::client::submit_client_request(&access, &create).await?;
        let query = {
            use gents_protocol::document_query::{
                fields::agent_request as fields, Filter, Query, Selection,
            };
            Query::select(Selection::doc_id())
                .filter(Filter::eq(fields::REQUEST_ID, &request_id))
                .limit(2)
                .render()
        };
        let response = access.read(&query).await?;
        let [row] = response["data"]["AgentRequest"]
            .as_array()
            .context("published AgentRequest query omitted rows")?
            .as_slice()
        else {
            anyhow::bail!("published AgentRequest is missing or ambiguous");
        };
        let doc_id = row["_docID"]
            .as_str()
            .context("published AgentRequest omitted document identity")?
            .to_owned();
        let queued_request = AgentRequest {
            retry_parent_request_doc_id: create.retry_parent_request_doc_id.clone(),
            purpose: create.purpose,
            doc_id,
            request_id,
            node_did: node_did.clone(),
            requester_did: Some(agent_did.clone()),
            agent_did: agent_did.clone(),
            session_id,
            content: content.to_string(),
            max_total_tokens: None,
            max_turns: None,
            input: create.input.clone(),
            execution_origin: Some(execution_origin.as_str().to_string()),
            created_at,
            deadline: None,
            execution_generation: None,
            execution_lease_expires_at: None,
            execution_lease_secs: None,
            executed_model_name: None,
            executed_reasoning_effort: None,
            executed_service_tier: None,
            executed_inference_profile_id: None,
            executed_runtime_generation: None,
            request_hop: 0,
            interrupt_generation: None,
            caused_by_parent_request_id: None,
            caused_by_parent_request_doc_id: None,
            caused_by_parent_tool_call_id: None,
            caused_by_parent_tool_call_doc_id: None,
            caused_by_trigger_id: create.caused_by_trigger_id,
            caused_by_trigger_kind: create.caused_by_trigger_kind,
            caused_by_source_doc_id: create.caused_by_source_doc_id,
            caused_by_correlation: create.caused_by_correlation,
            caused_by_trigger_context: create.caused_by_trigger_context,
            workspace_id: None,
            workspace_owner_node_did: None,
            workspace_authority: None,
            workspace_seal_hash: None,
        };
        let request = crate::request::admission::verify_fresh_local_self_request(
            &node,
            identity.as_ref(),
            &queued_request,
            &agent_did,
            operator_tool_root.as_deref(),
        )
        .await?;
        let mut lifecycle = Self::new_with_execution_binding(
            node,
            request,
            deadline_duration_secs,
            execution_origin,
            backend_id,
        );
        if let Some(identity) = managed_identity {
            lifecycle.bind_managed_agent(identity.as_ref())?;
        }
        Ok(lifecycle)
    }

    pub fn request(&self) -> &AgentRequest {
        &self.request
    }

    pub(crate) fn claimed_client_provenance(
        &self,
    ) -> Option<crate::request::admission::ClaimedClientProvenance> {
        if !matches!(
            self.state,
            LocalLifecycleState::Claimed | LocalLifecycleState::Streaming
        ) {
            return None;
        }
        self.client_claim_admission
            .as_ref()?
            .claimed_provenance(&self.request)
    }

    pub fn claimed_tool_context(&self) -> anyhow::Result<gents_loop::tool::ToolRequestContext> {
        anyhow::ensure!(
            matches!(
                self.state,
                LocalLifecycleState::Claimed | LocalLifecycleState::Streaming
            ),
            "tool context requires a committed request claim"
        );
        let admitted_client = self.claimed_client_provenance().map(|provenance| {
            gents_loop::tool::AdmittedClientContext {
                signer_did: provenance.signer_did,
                request_doc_id: provenance.request_doc_id,
                session_doc_id: provenance.session_doc_id,
                agent_doc_id: provenance.agent_doc_id,
            }
        });
        Ok(gents_loop::tool::ToolRequestContext {
            request_id: self.request.request_id.clone(),
            request_doc_id: self.request.doc_id.clone(),
            node_did: self.request.node_did.clone(),
            agent_did: self.request.agent_did.clone(),
            session_id: self.request.session_id.clone(),
            caused_by_source_doc_id: self.request.caused_by_source_doc_id.clone(),
            admitted_client,
        })
    }

    pub fn execution_generation(&self) -> anyhow::Result<&str> {
        self.execution_lease
            .as_ref()
            .map(|lease| lease.generation.as_str())
            .ok_or_else(|| anyhow::anyhow!("request has no active execution generation"))
    }

    pub fn backend_id(&self) -> &str {
        &self.backend_id
    }

    pub fn agent_did(&self) -> &str {
        &self.agent_did
    }
}

pub(super) struct LabeledSessionRows {
    pub(super) decoded: Vec<gents_protocol::session::SessionOwnerRow>,
    pub(super) undecodable: Vec<anyhow::Error>,
}

async fn labeled_session_rows_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentRequest,
) -> Result<LabeledSessionRows> {
    let query = {
        use gents_protocol::document_query::{
            fields::agent_session as fields, Filter, Query, Selection,
        };
        Query::select(Selection::owned(
            gents_protocol::session::AGENT_SESSION_FIELDS,
        ))
        .filter(Filter::eq(fields::NODE_DID, &request.node_did))
        .filter(Filter::eq(fields::SESSION_ID, &request.session_id))
        .render()
    };
    let response = txn.run(&query).await?;
    let rows = response["data"]["AgentSession"]
        .as_array()
        .context("AgentSession query omitted rows")?;
    let mut decoded = Vec::new();
    let mut undecodable = Vec::new();
    for row in rows {
        match gents_protocol::session::decode_session_row(row) {
            Ok(row) => decoded.push(row),
            Err(error) => undecodable.push(error.into()),
        }
    }
    Ok(LabeledSessionRows {
        decoded,
        undecodable,
    })
}

/// The calling request and opening document recorded when a request creates a
/// session. Task delivery evidence is added in the same creation transaction.
/// `ensure_session_in_txn` preserves existing session provenance.
pub fn created_session_provenance(
    request: &AgentRequest,
) -> Option<gents_protocol::session::SessionProvenance> {
    let parent = request.caused_by_parent_request_doc_id.clone();
    let opening = request.caused_by_parent_tool_call_doc_id.is_some()
        || request.has_automated_trigger_lineage();
    if parent.is_none() && !opening {
        return None;
    }
    Some(gents_protocol::session::SessionProvenance {
        parent_request_doc_id: parent,
        started_by: request.input.started_by.clone(),
        opening_request_doc_id: opening.then(|| request.doc_id.clone()),
        ..Default::default()
    })
}

struct TaskFireEvidence<'a> {
    node: &'a str,
    session: &'a str,
    request: &'a str,
    task: &'a str,
    valid: bool,
}

fn task_for_opening<'a>(
    node: &str,
    session: &str,
    request: &str,
    fires: &'a [TaskFireEvidence<'a>],
) -> Option<&'a str> {
    let [fire] = fires else { return None };
    (fire.valid && fire.node == node && fire.session == session && fire.request == request)
        .then_some(fire.task)
}

pub async fn created_session_provenance_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentRequest,
) -> Result<Option<gents_protocol::session::SessionProvenance>> {
    let mut provenance = created_session_provenance(request);
    let kind = request.caused_by_trigger_kind.as_deref();
    if !matches!(kind, Some("manual" | "event" | "schedule")) {
        return Ok(provenance);
    }
    let query = {
        use gents_protocol::document_query::{
            fields::trigger_fire as fields, Filter, Query, Selection,
        };
        Query::select(
            Selection::new()
                .field(fields::FIRE_KEY)
                .field(fields::OWNER_DID)
                .field(fields::REQUEST_ID)
                .field(fields::SESSION_ID)
                .field(fields::TRIGGER_ID)
                .field(fields::TASK_ID)
                .field(fields::SOURCE_COLLECTION)
                .field(fields::SOURCE_DOC_ID),
        )
        .filter(Filter::eq(fields::OWNER_DID, &request.node_did))
        .filter(Filter::eq(fields::REQUEST_ID, &request.request_id))
        .limit(2)
        .render()
    };
    let response = txn.run(&query).await?;
    let rows = response
        .pointer("/data/TriggerFire")
        .and_then(serde_json::Value::as_array)
        .context("Task fire query omitted rows")?;
    let evidence: Vec<_> = rows
        .iter()
        .map(|row| {
            let node = row["owner_did"].as_str().unwrap_or_default();
            let session = row["session_id"].as_str().unwrap_or_default();
            let request_id = row["request_id"].as_str().unwrap_or_default();
            let trigger = row["trigger_id"].as_str().unwrap_or_default();
            let task = row["task_id"].as_str().unwrap_or_default();
            let kind_matches = match kind {
                Some("manual") => {
                    request.caused_by_trigger_id.is_none()
                        && row["source_collection"].as_str() == Some("Task")
                        && trigger.starts_with(&format!("manual:{task}:"))
                }
                Some("event") => {
                    request.caused_by_trigger_id.as_deref() == Some(trigger)
                        && request.caused_by_source_doc_id.as_deref()
                            == row["source_doc_id"].as_str()
                }
                Some("schedule") => request.caused_by_trigger_id.as_deref() == Some(trigger),
                _ => false,
            };
            TaskFireEvidence {
                node,
                session,
                request: request_id,
                task,
                valid: kind_matches
                    && gents_protocol::trigger_delivery::verified_task_fire(
                        row, node, session, request_id, trigger,
                    )
                    .is_some(),
            }
        })
        .collect();
    if let Some(task) = task_for_opening(
        &request.node_did,
        &request.session_id,
        &request.request_id,
        &evidence,
    ) {
        let origin = provenance.get_or_insert_with(Default::default);
        origin.task_id = Some(task.to_owned());
        origin.opening_request_doc_id = Some(request.doc_id.clone());
    }
    Ok(provenance)
}

pub async fn apply_request_session_projection(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentRequest,
    now: &str,
) -> Result<()> {
    let rows = labeled_session_rows_in_txn(txn, request).await?;
    if let Some(error) = rows.undecodable.into_iter().next() {
        return Err(error
            .context("AgentSession row under the claimed session label failed canonical decode"));
    }
    if rows.decoded.len() > 1 {
        return Err(ClaimAdmissionError::SessionScopeMismatch {
            session_id: request.session_id.clone(),
            reason: "ambiguous session owner".to_owned(),
        }
        .into());
    }
    if let Some(existing) = rows.decoded.first() {
        if existing.session.requester_did != request.requester_did {
            return Err(ClaimAdmissionError::SessionScopeMismatch {
                session_id: request.session_id.clone(),
                reason: "the request's requester does not own the session".to_owned(),
            }
            .into());
        }
        if existing.session.agent_did != request.agent_did {
            return Err(ClaimAdmissionError::SessionAgentMismatch {
                session_id: request.session_id.clone(),
                existing_agent_did: existing.session.agent_did.clone(),
                requested_agent_did: request.agent_did.clone(),
            }
            .into());
        }
    }
    let is_bg_wake = super::is_background_completion_request(&request.input);
    anyhow::ensure!(
        !rows.decoded.is_empty() || !is_bg_wake,
        "background completion wake requires an existing session"
    );
    anyhow::ensure!(
        !rows.decoded.is_empty() || !is_client_request_in_txn(txn, request).await?,
        "Client request is missing its atomically created session"
    );
    let reopened = if is_bg_wake {
        let existing = rows
            .decoded
            .first()
            .context("background completion wake requires an existing session")?;
        anyhow::ensure!(
            super::wake_eligibility::session_is_open(&existing.session),
            "background completion wake cannot reopen a closed or archived session"
        );
        false
    } else {
        let provenance = if rows.decoded.is_empty() {
            created_session_provenance_in_txn(txn, request).await?
        } else {
            created_session_provenance(request)
        };
        session::ensure_session_in_txn(
            txn,
            crate::session::NewAgentSession {
                session_id: &request.session_id,
                node_did: &request.node_did,
                agent_did: &request.agent_did,
                requester_did: request.requester_did.as_deref(),
                title: request.input.initial_title.clone(),
                provenance,
                created_at: now,
            },
        )
        .await?;
        session::reopen_session_in_txn(
            txn,
            &request.session_id,
            &request.node_did,
            request.requester_did.as_deref(),
            now,
        )
        .await?
    };
    let owner = gents_store::config_client::agent_session::load_agent_session_row_in_txn(
        txn,
        &request.node_did,
        &request.session_id,
        request.requester_did.as_deref(),
    )
    .await?
    .context("claimed session disappeared")?;
    let facts = session::load_scoped_request_facts_in_txn(txn, &owner.session, false).await?;
    let incoming = facts
        .iter()
        .find(|fact| {
            fact.observed.request_doc_id == request.doc_id
                && fact.observed.request_id == request.request_id
        })
        .context("claimed request missing from its exact session scope")?;
    let preview = session::request_preview_in_txn(txn, request).await?;
    let advanced =
        session::advance_session_request_observation_in_txn(txn, incoming, preview, now).await?;
    if !reopened && !advanced {
        session::touch_session_in_txn(txn, &owner, now).await?;
    }
    Ok(())
}

pub(crate) async fn project_refused_request_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentRequest,
    now: &str,
) -> Result<()> {
    if request.purpose != gents_protocol::request_admission::RequestPurpose::Normal
        || request.node_did.trim().is_empty()
        || request.session_id.trim().is_empty()
        || request.agent_did.trim().is_empty()
    {
        return Ok(());
    }
    let rows = labeled_session_rows_in_txn(txn, request).await?;
    if !rows.undecodable.is_empty() {
        tracing::warn!(
            target: session::REFUSAL_PROJECTION_EVENT_TARGET,
            session_id = %request.session_id,
            request_id = %request.request_id,
            undecodable_rows = rows.undecodable.len(),
            "refused request leaves its session untouched: an AgentSession row under the label \
             failed canonical decode"
        );
        return Ok(());
    }
    if let Some(existing) = rows.decoded.first() {
        if rows.decoded.len() > 1
            || existing.session.requester_did != request.requester_did
            || existing.session.agent_did != request.agent_did
        {
            return Ok(());
        }
    }
    project_refused_request_onto_session_in_txn(txn, request, now, rows.decoded.is_empty()).await
}

/// Lean `RequestBacklog.RefusedSession`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum RefusedSession {
    Leave,
    Advance,
    Create,
}

/// Lean `RequestBacklog.refusedSession`.
fn refused_session(
    session_exists: bool,
    background_wake: bool,
    client_request: bool,
    interactive: bool,
) -> RefusedSession {
    if session_exists {
        RefusedSession::Advance
    } else if interactive && !background_wake && !client_request {
        RefusedSession::Create
    } else {
        RefusedSession::Leave
    }
}

async fn project_refused_request_onto_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentRequest,
    now: &str,
    new_session: bool,
) -> Result<()> {
    let is_bg_wake = super::is_background_completion_request(&request.input);
    let projection = refused_session(
        !new_session,
        is_bg_wake,
        new_session && is_client_request_in_txn(txn, request).await?,
        request.execution_origin.as_deref() == Some(ExecutionOrigin::Interactive.as_str()),
    );
    if projection == RefusedSession::Leave {
        return Ok(());
    }
    if !is_bg_wake {
        let provenance = if new_session {
            created_session_provenance_in_txn(txn, request).await?
        } else {
            created_session_provenance(request)
        };
        session::ensure_session_in_txn(
            txn,
            crate::session::NewAgentSession {
                session_id: &request.session_id,
                node_did: &request.node_did,
                agent_did: &request.agent_did,
                requester_did: request.requester_did.as_deref(),
                title: request.input.initial_title.clone(),
                provenance,
                created_at: now,
            },
        )
        .await?;
    }
    let owner = gents_store::config_client::agent_session::load_agent_session_row_in_txn(
        txn,
        &request.node_did,
        &request.session_id,
        request.requester_did.as_deref(),
    )
    .await?
    .context("refused session disappeared")?;
    let incoming: Result<_> = async {
        let facts = session::load_scoped_request_facts_in_txn(txn, &owner.session, false).await?;
        let incoming = facts
            .iter()
            .find(|fact| {
                fact.observed.request_doc_id == request.doc_id
                    && fact.observed.request_id == request.request_id
            })
            .cloned()
            .context("refused request missing from its exact session scope")?;
        let preview = session::request_preview_in_txn(txn, request).await?;
        Ok((incoming, preview))
    }
    .await;
    let (incoming, preview) = match incoming {
        Ok(incoming) => incoming,
        Err(error) => {
            tracing::warn!(
                target: session::REFUSAL_PROJECTION_EVENT_TARGET,
                session_id = %request.session_id,
                request_id = %request.request_id,
                error = %error,
                "refused request skipped its session projection; the refusal itself persists in \
                 this transaction"
            );
            return Ok(());
        }
    };
    session::advance_refused_request_observation_in_txn(txn, &incoming, preview, now).await?;
    Ok(())
}

#[cfg(test)]
mod refused_session_tests {
    use super::*;

    #[test]
    fn refused_session_matches_lean() {
        gents_lean_vocab::families::request_backlog_refused_session::replay(|input| {
            refused_session(
                input.session_exists,
                input.background_wake,
                input.client_request,
                input.interactive,
            )
        });
    }
}

#[cfg(test)]
mod session_message_tests {
    use super::*;
    use gents_store::test_support::{pin_fixed_signing_identity, PIN_FIXED_DID};

    #[nuclei::test]
    async fn session_message_request_carries_the_cwd() {
        let tempdir = tempfile::tempdir().unwrap();
        let identity = pin_fixed_signing_identity(tempdir.path());
        let binding = gents_store::identity::provision_agent_identity(&identity).unwrap();
        let agent = gents_store::identity::resolve_agent_identity(&identity, &binding).unwrap();
        let signer = agent.managed_agent_signer().unwrap();
        let cause = SessionMessageCause {
            caller_node_did: PIN_FIXED_DID.to_owned(),
            caller_agent_did: binding.agent_did.clone(),
            caller_session_id: "caller-session".to_owned(),
            caller_requester_did: None,
            caller_request_id: "caller-request".to_owned(),
            caller_request_doc_id: "caller-request-doc".to_owned(),
            caller_hop: 0,
            tool_call_id: "tool-call".to_owned(),
            tool_call_doc_id: "tool-call-doc".to_owned(),
            correlation: None,
        };
        let target = SessionMessageTarget {
            node_did: PIN_FIXED_DID.to_owned(),
            agent_did: "agent-1".to_owned(),
            session_id: "session-1".to_owned(),
        };
        let build = |cwd: Option<String>| {
            build_session_message_request(
                &cause,
                &target,
                SessionMessageRequest {
                    content: "hello",
                    title: None,
                    request_id: "req-cwd",
                    retry_key: None,
                    hop: 1,
                    input: gents_protocol::request_input::RequestInput {
                        cwd,
                        ..Default::default()
                    },
                },
                &signer,
            )
        };
        let carried = build(Some("/work/tree".to_owned())).await.unwrap();
        assert_eq!(carried.input.cwd.as_deref(), Some("/work/tree"));
        let source = carried.input.started_by.as_ref().unwrap();
        assert_eq!(source.node_did, cause.caller_node_did);
        assert_eq!(source.session_id, cause.caller_session_id);
        assert_eq!(source.requester_did, cause.caller_requester_did);
        assert_eq!(
            carried.input.reissued("physical-source").started_by,
            carried.input.started_by
        );
        assert!(carried.input.for_fresh_session().started_by.is_none());
        let unset = build(None).await.unwrap();
        assert_eq!(unset.input.cwd, None);
    }

    #[nuclei::test]
    async fn session_message_content_names_its_sender_after_skill_selection() {
        let tempdir = tempfile::tempdir().unwrap();
        let identity = pin_fixed_signing_identity(tempdir.path());
        let binding = gents_store::identity::provision_agent_identity(&identity).unwrap();
        let agent = gents_store::identity::resolve_agent_identity(&identity, &binding).unwrap();
        let signer = agent.managed_agent_signer().unwrap();
        let cause = SessionMessageCause {
            caller_node_did: PIN_FIXED_DID.to_owned(),
            caller_agent_did: binding.agent_did.clone(),
            caller_session_id: "sender-s2".to_owned(),
            caller_requester_did: None,
            caller_request_id: "caller-request".to_owned(),
            caller_request_doc_id: "caller-request-doc".to_owned(),
            caller_hop: 0,
            tool_call_id: "tool-call".to_owned(),
            tool_call_doc_id: "tool-call-doc".to_owned(),
            correlation: None,
        };
        let target = SessionMessageTarget {
            node_did: PIN_FIXED_DID.to_owned(),
            agent_did: "agent-1".to_owned(),
            session_id: "session-1".to_owned(),
        };
        let create = build_session_message_request(
            &cause,
            &target,
            SessionMessageRequest {
                content: "/triage\nlook at it",
                title: None,
                request_id: "req-sender",
                retry_key: None,
                hop: 1,
                input: gents_protocol::request_input::RequestInput::default(),
            },
            &signer,
        )
        .await
        .unwrap();
        assert_eq!(create.input.selected_skill_ids, ["triage"]);
        assert_eq!(
            create.content,
            format!(
                "[message agent:{} session:sender-s2 node:did:key:z6Mkmuzz..rco7 · at:{} \
                 · cause:caller-request]\n\nlook at it",
                binding.agent_did, create.created_at
            )
        );
    }
}

#[cfg(test)]
mod session_provenance_tests {
    use super::*;

    #[test]
    fn task_provenance_matches_generated_opening_cases() {
        gents_lean_vocab::families::contracts_task_opening::replay(|i| {
            let values: Vec<_> = i
                .fires
                .iter()
                .map(|fire| {
                    (
                        fire.node.to_string(),
                        fire.session.to_string(),
                        fire.request.to_string(),
                        fire.task.to_string(),
                        fire.valid,
                    )
                })
                .collect();
            let fires: Vec<_> = values
                .iter()
                .map(|(node, session, request, task, valid)| TaskFireEvidence {
                    node,
                    session,
                    request,
                    task,
                    valid: *valid,
                })
                .collect();
            gents_lean_vocab::families::contracts_task_opening::TaskOpeningOutput {
                task: task_for_opening("1", "10", "20", &fires)
                    .map(|task| task.parse::<u64>().unwrap()),
            }
        });
    }
}

async fn is_client_request_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &AgentRequest,
) -> Result<bool> {
    let query = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, Filter, Query, Selection,
        };
        Query::select(Selection::new().field(fields::ADMISSION_KIND))
            .filter(Filter::eq(fields::DOC_ID, &request.doc_id))
            .limit(1)
            .render()
    };
    let response = txn.run(&query).await?;
    let row = response
        .pointer("/data/AgentRequest/0")
        .context("session projection request disappeared")?;
    Ok(row
        .get("admission_kind")
        .and_then(serde_json::Value::as_str)
        == Some("client"))
}
