use super::*;
use anyhow::Context;
use gents_protocol::session::{decode_session_row, validate_agent_session, SESSION_SCOPE_FIELDS};
use gents_store::config_client::agent_session::{
    load_agent_session_owner_in_txn, load_agent_session_row_in_txn,
};

/// Reserve a PluginJob child in the transaction that will publish its opening.
/// The exact pinned job and its authenticated parent are checked before any write.
pub(crate) async fn stage_plugin_job_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> Result<String> {
    let (session_doc, agent) = stage_caused_session_in_txn(
        txn,
        create,
        gents_protocol::request_input::SessionCreationIntent::PluginJob,
    )
    .await?;
    stage_created_session_relationships_in_txn(
        txn,
        &session_doc,
        &agent,
        &identity::Did::new(&create.agent_did)?,
    )
    .await?;
    Ok(session_doc)
}

/// Record a verified opening and creation receipt before its transaction commits.
pub(crate) async fn finalize_plugin_job_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    create: &gents_protocol::request_admission::AgentRequestCreate,
    session_doc: &str,
    opening_doc: &str,
) -> Result<()> {
    use gents_protocol::session::{
        SessionCreationCause, SessionCreationStarter, SessionProvenance,
    };

    let source = create
        .input
        .started_by
        .as_ref()
        .context("job child lacks source")?;
    let parent = create
        .caused_by_parent_request_doc_id
        .as_deref()
        .context("job child lacks parent")?;
    let row = verify_caused_opening_in_txn(txn, create, session_doc, opening_doc, false).await?;
    anyhow::ensure!(
        crate::session::origin::plugin_job_creation_binding(txn, &row)
            .await?
            .is_some(),
        "job child opening differs from its pinned spawn"
    );
    let mut provenance = SessionProvenance {
        parent_request_doc_id: Some(parent.to_owned()),
        started_by: Some(source.clone()),
        opening_request_doc_id: Some(opening_doc.to_owned()),
        ..Default::default()
    };
    anyhow::ensure!(
        crate::session::origin::verified_starter_in_txn(
            txn,
            &provenance,
            &create.node_did,
            &create.session_id,
            Some(&create.requester_did),
            &create.agent_did,
        )
        .await?
        .as_ref()
            == Some(source),
        "job child starter differs from its opening"
    );
    let receipt = crate::session::origin::issue_creation_receipt_in_txn(
        txn,
        &create.node_did,
        &create.session_id,
        session_doc,
        Some(&create.requester_did),
        &create.agent_did,
        Some(opening_doc),
    )
    .await?
    .context("job child creation receipt unavailable")?;
    anyhow::ensure!(
        receipt.cause == SessionCreationCause::PluginJob
            && receipt.starter
                == Some(SessionCreationStarter {
                    source: source.clone(),
                    parent_request_doc_id: parent.to_owned()
                }),
        "job child receipt differs from its verified starter"
    );
    provenance.creation_receipt = Some(receipt);
    let mutation = format!(
        r#"mutation($input: AgentSessionMutationInputArg!) {{ update_AgentSession(docID: "{}", input: $input) {{ _docID }} }}"#,
        escape_graphql_string(session_doc),
    );
    let response = txn
        .execute_client_signed_update(
            &mutation,
            &serde_json::json!({"input": {"provenance": provenance}}),
            gents_protocol::schemas::AGENT_SESSION,
        )
        .await?;
    anyhow::ensure!(
        response["data"]["update_AgentSession"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1 && rows[0]["_docID"] == session_doc),
        "job child provenance update did not match its session"
    );
    Ok(())
}

/// The caller must finalize this provisional session in the same transaction
/// and propagate every finalization failure so its immutable starter cannot
/// become durable without the verified opening request and tool receipt.
pub(crate) async fn stage_agent_new_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> Result<String> {
    let (session_doc, _) = stage_caused_session_in_txn(
        txn,
        create,
        gents_protocol::request_input::SessionCreationIntent::AgentNew,
    )
    .await?;
    Ok(session_doc)
}

/// The created session and the Agent it is filed under. `create` is not bound
/// to its physical targets yet, so the Agent is read here.
async fn stage_caused_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    create: &gents_protocol::request_admission::AgentRequestCreate,
    expected: gents_protocol::request_input::SessionCreationIntent,
) -> Result<(String, String)> {
    use gents_protocol::request_input::SessionCreationIntent;
    use gents_protocol::row::AgentRequestRow;
    use gents_protocol::session::SessionProvenance;

    let source = create
        .input
        .started_by
        .as_ref()
        .context("agent_new lacks its source session")?;
    let parent_doc = create
        .caused_by_parent_request_doc_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .context("agent_new lacks its parent request")?;
    let tool_doc = create
        .caused_by_parent_tool_call_doc_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .context("agent_new lacks its parent tool call")?;
    anyhow::ensure!(
        txn.actor_did() == Some(create.requester_did.as_str())
            && create.admission.signer_did == create.requester_did
            && create.input.session_creation == Some(expected)
            && txn
                .managed_agent_signer()
                .is_some_and(|signer| signer.did() == create.requester_did)
            && source.node_did == create.node_did
            && !create.node_did.trim().is_empty()
            && !create.agent_did.trim().is_empty()
            && !create.session_id.trim().is_empty(),
        "agent_new provisional session does not match its authenticated local author"
    );
    chrono::DateTime::parse_from_rfc3339(&create.created_at)
        .context("invalid session created_at")?;
    let candidate = AgentRequestRow {
        request_id: create.request_id.clone(),
        requester_did: Some(create.requester_did.clone()),
        admission_signer_did: Some(create.admission.signer_did.clone()),
        session_id: Some(create.session_id.clone()),
        retry_key: create.retry_key.clone(),
        caused_by_parent_request_doc_id: create.caused_by_parent_request_doc_id.clone(),
        caused_by_parent_request_id: create.caused_by_parent_request_id.clone(),
        caused_by_parent_tool_call_doc_id: create.caused_by_parent_tool_call_doc_id.clone(),
        caused_by_parent_tool_call_id: create.caused_by_parent_tool_call_id.clone(),
        ..Default::default()
    };
    let verified = crate::session::origin::verified_agent_source(txn, &candidate)
        .await?
        .context("agent_new source is unavailable or invalid")?;
    anyhow::ensure!(
        verified.node_did == source.node_did
            && verified.session_id == source.session_id
            && verified.requester_did == source.requester_did,
        "agent_new source differs from its authenticated parent"
    );
    match expected {
        SessionCreationIntent::AgentNew => {
            let tool = {
                use gents_protocol::document_query::{
                    fields::agent_tool_call as fields, Filter, Query, Selection,
                };
                let rendered = Query::select(
                    Selection::doc_id()
                        .field(fields::TOOL_NAME)
                        .field(fields::AWAIT_MODE),
                )
                .filter(Filter::eq(fields::DOC_ID, tool_doc))
                .limit(2)
                .render();
                txn.run(&rendered).await?
            };
            let tool_rows = tool["data"]["AgentToolCall"]
                .as_array()
                .context("agent new tool lookup omitted rows")?;
            anyhow::ensure!(
                tool_rows.len() == 1
                    && tool_rows[0]["_docID"] == tool_doc
                    && tool_rows[0]["tool_name"] == gents_protocol::tool_names::AGENT_TOOL_NAME
                    && tool_rows[0]["await_mode"] == "background",
                "agent new source is not its accepted tool call"
            );
        }
        SessionCreationIntent::PluginJob => {
            anyhow::ensure!(
                crate::session::origin::plugin_job_creation_binding(txn, &candidate)
                    .await?
                    .is_some(),
                "job child does not match its pinned spawn"
            );
        }
    }
    let existing =
        load_agent_session_owner_in_txn(txn, &create.node_did, &create.session_id).await?;
    anyhow::ensure!(
        existing.is_none(),
        "agent_new session identity already exists"
    );
    let provenance = SessionProvenance {
        parent_request_doc_id: Some(parent_doc.to_owned()),
        started_by: Some(source.clone()),
        ..Default::default()
    };
    let (agent, _) = gents_documents::read_desired_state_record_in_txn(
        txn,
        gents_store::collection::Collection::Agent,
        &create.node_did,
        &create.agent_did,
    )
    .await?
    .context("new session's Agent is unavailable")?;
    let response = txn.execute_with_variables(
        "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
        &serde_json::json!({"input": {
            "_agentID": agent,
            "session_id": create.session_id, "node_did": create.node_did,
            "requester_did": create.requester_did, "agent_did": create.agent_did,
            "created_at": create.created_at, "title": create.input.initial_title,
            "relationships_pending": true, "started_by_node_did": source.node_did,
            "started_by_session_id": source.session_id, "provenance": provenance
        }}),
    ).await?;
    let session_doc = gents_store::graphql::created_doc_id(&response, "AgentSession")?;
    super::interrupt_marker::create_in_txn(txn, &session_doc, &create.node_did, &create.session_id)
        .await?;
    Ok((session_doc, agent))
}

async fn verify_caused_opening_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    create: &gents_protocol::request_admission::AgentRequestCreate,
    session_doc_id: &str,
    opening_doc_id: &str,
    relationships_pending: bool,
) -> Result<gents_protocol::row::AgentRequestRow> {
    use gents_protocol::request_admission::AgentRequestAdmissionKind;
    use gents_protocol::session::SessionProvenance;
    let source = create
        .input
        .started_by
        .as_ref()
        .context("child lacks its source session")?;
    let parent = create
        .caused_by_parent_request_doc_id
        .as_deref()
        .context("child lacks its parent request")?;
    anyhow::ensure!(
        txn.actor_did() == Some(create.requester_did.as_str())
            && create.admission.kind == AgentRequestAdmissionKind::Client
            && create.admission.signer_did == create.requester_did
            && create.session_doc_id.as_deref() == Some(session_doc_id)
            && create
                .agent_doc_id
                .as_deref()
                .is_some_and(|id| !id.is_empty()),
        "agent_new signed physical targets or actor differ"
    );
    let session = load_agent_session_owner_in_txn(txn, &create.node_did, &create.session_id)
        .await?
        .context("agent_new provisional session disappeared")?;
    anyhow::ensure!(
        session.doc_id == session_doc_id
            && session.session.agent_did == create.agent_did
            && session.session.requester_did.as_deref() == Some(create.requester_did.as_str()),
        "agent_new provisional session binding changed"
    );
    let provisional = SessionProvenance {
        parent_request_doc_id: Some(parent.to_owned()),
        started_by: Some(source.clone()),
        ..Default::default()
    };
    anyhow::ensure!(
        session.session.provenance.as_ref() == Some(&provisional),
        "agent_new provisional source changed"
    );
    let session_row = {
        use gents_protocol::document_query::{
            fields::agent_session as fields, Filter, Query, Selection,
        };
        let rendered = Query::select(
            Selection::doc_id()
                .field(fields::RELATIONSHIPS_PENDING)
                .field(fields::STARTED_BY_NODE_DID)
                .field(fields::STARTED_BY_SESSION_ID),
        )
        .filter(Filter::eq(fields::DOC_ID, session_doc_id))
        .limit(2)
        .render();
        txn.run(&rendered).await?
    };
    let session_rows = session_row["data"]["AgentSession"]
        .as_array()
        .context("agent_new provisional lookup omitted rows")?;
    anyhow::ensure!(
        session_rows.len() == 1
            && session_rows[0]["_docID"] == session_doc_id
            && session_rows[0]["relationships_pending"] == relationships_pending
            && session_rows[0]["started_by_node_did"] == source.node_did
            && session_rows[0]["started_by_session_id"] == source.session_id,
        "agent_new provisional immutable starter changed"
    );
    let response = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, Filter, Query, Selection,
        };
        let rendered = Query::select(Selection::owned(
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
        ))
        .filter(Filter::eq(fields::DOC_ID, opening_doc_id))
        .limit(2)
        .render();
        txn.run(&rendered).await?
    };
    let rows = response["data"]["AgentRequest"]
        .as_array()
        .context("agent_new opening lookup omitted rows")?;
    let [row] = rows.as_slice() else {
        anyhow::bail!("agent_new opening request is unavailable or ambiguous")
    };
    let row: gents_protocol::row::AgentRequestRow = serde_json::from_value(row.clone())?;
    gents_store::identity::request_receipt::verify_request_receipt_signature(&row)?;
    let signature = bs58::encode(&create.admission.signature).into_string();
    anyhow::ensure!(
        row.doc_id.as_deref() == Some(opening_doc_id)
            && row.request_id == create.request_id
            && row.session_doc_id.as_deref() == Some(session_doc_id)
            && row.agent_doc_id == create.agent_doc_id
            && row.admission_signer_did.as_deref() == Some(create.requester_did.as_str())
            && row.admission_signature.as_deref() == Some(signature.as_str())
            && gents_store::identity::request_receipt::signed_request_matches_create(&row, create)?,
        "agent_new staged opening differs from its signed intent"
    );
    Ok(row)
}

/// Complete the provisional session before its transaction can commit.
pub(crate) async fn finalize_agent_new_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    create: &gents_protocol::request_admission::AgentRequestCreate,
    session_doc_id: &str,
    opening_doc_id: &str,
) -> Result<()> {
    use gents_protocol::session::{
        SessionCreationCause, SessionCreationStarter, SessionProvenance,
    };

    let source = create
        .input
        .started_by
        .as_ref()
        .context("agent_new lacks its source session")?;
    let parent = create
        .caused_by_parent_request_doc_id
        .as_deref()
        .context("agent_new lacks its parent request")?;
    let tool = create
        .caused_by_parent_tool_call_doc_id
        .as_deref()
        .context("agent_new lacks its parent tool")?;
    let row =
        verify_caused_opening_in_txn(txn, create, session_doc_id, opening_doc_id, true).await?;
    anyhow::ensure!(
        crate::session::origin::agent_new_binding_in_txn(txn, &row, opening_doc_id)
            .await?
            .as_deref()
            == Some(tool),
        "agent_new tool receipt does not match its opening"
    );
    let mut provenance = SessionProvenance {
        parent_request_doc_id: Some(parent.to_owned()),
        started_by: Some(source.clone()),
        opening_request_doc_id: Some(opening_doc_id.to_owned()),
        ..Default::default()
    };
    anyhow::ensure!(
        crate::session::origin::verified_starter_in_txn(
            txn,
            &provenance,
            &create.node_did,
            &create.session_id,
            Some(&create.requester_did),
            &create.agent_did
        )
        .await?
        .as_ref()
            == Some(source),
        "agent_new starter does not match its opening"
    );
    let receipt = crate::session::origin::issue_creation_receipt_in_txn(
        txn,
        &create.node_did,
        &create.session_id,
        session_doc_id,
        Some(&create.requester_did),
        &create.agent_did,
        Some(opening_doc_id),
    )
    .await?
    .context("agent_new target creation receipt unavailable")?;
    anyhow::ensure!(
        receipt.cause == SessionCreationCause::AgentNew
            && receipt.cause_binding == tool
            && receipt.starter
                == Some(SessionCreationStarter {
                    source: source.clone(),
                    parent_request_doc_id: parent.to_owned()
                }),
        "agent_new creation receipt differs from verified starter"
    );
    provenance.creation_receipt = Some(receipt);
    let doc = escape_graphql_string(session_doc_id);
    let result = txn.execute_with_variables(
        &format!(r#"mutation($provenance: JSON) {{ update_AgentSession(docID: "{doc}", filter: {{ relationships_pending: {{ _eq: true }} }}, input: {{ provenance: $provenance }}) {{ _docID }} }}"#),
        &serde_json::json!({"provenance": provenance}),
    ).await?;
    let updated = result["data"]["update_AgentSession"]
        .as_array()
        .context("agent_new provenance update omitted rows")?;
    anyhow::ensure!(
        updated.len() == 1 && updated[0]["_docID"] == session_doc_id,
        "agent_new provenance update did not match its provisional session"
    );
    Ok(())
}

/// Finish a newly created session's native relationships as its creator.
/// Retry only the retained creation intent: replaying a completed creation
/// after an explicit revocation would otherwise restore that grant.
pub async fn grant_created_session_relationships(
    access: &gents_store::config_client::ConfigAccess,
    session_doc_id: &str,
    agent_doc_id: &str,
    agent_did: &str,
) -> Result<()> {
    let target = identity::Did::new(agent_did)?;
    access
        .transact_write("session.relationships_published", |txn| {
            let target = &target;
            Box::pin(async move {
                let actor = txn
                    .actor_did()
                    .context("session relationship publication requires an actor")?;
                let response = {
                    use gents_protocol::document_query::{
                        fields::agent_session as fields, Filter, Query, Selection,
                    };
                    let rendered = Query::select(
                        Selection::doc_id()
                            .field(fields::NODE_DID)
                            .field(fields::AGENT_DID)
                            .field(fields::RELATIONSHIPS_PENDING),
                    )
                    .filter(Filter::eq(fields::DOC_ID, session_doc_id))
                    .limit(2)
                    .render();
                    txn.run(&rendered).await?
                };
                let rows = response["data"]["AgentSession"]
                    .as_array()
                    .context("session relationship recovery omitted rows")?;
                let [row] = rows.as_slice() else {
                    anyhow::bail!("session relationship recovery requires one visible session");
                };
                anyhow::ensure!(
                    row["_docID"].as_str() == Some(session_doc_id)
                        && row["agent_did"].as_str() == Some(agent_did),
                    "session relationship recovery cannot verify the selected agent"
                );
                let node_did = row["node_did"]
                    .as_str()
                    .context("session relationship recovery omitted node identity")?;
                let (actual_agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Agent,
                    node_did,
                    agent_did,
                )
                .await?
                .context("session relationship recovery selected agent is unavailable")?;
                anyhow::ensure!(
                    actual_agent_doc == agent_doc_id,
                    "session relationship recovery selected agent document changed"
                );
                match row["relationships_pending"].as_bool() {
                    Some(false) => return Ok::<(), anyhow::Error>(()),
                    Some(true) => {}
                    None => anyhow::bail!("session relationship publication marker is unavailable"),
                }
                let owners = txn
                    .document_owners("AgentSession", &[session_doc_id.to_owned()])
                    .await?;
                anyhow::ensure!(
                    owners.len() == 1
                        && owners[0].doc_id == session_doc_id
                        && owners[0].visible
                        && owners[0]
                            .owner
                            .as_ref()
                            .is_some_and(|owner| owner.as_str() == actor),
                    "session relationship publication requires its native creator"
                );
                stage_created_session_relationships_in_txn(
                    txn,
                    session_doc_id,
                    agent_doc_id,
                    target,
                )
                .await
            })
        })
        .await
}

/// Stage the relationships only for a session created by this transaction, or
/// after its caller has verified the retained creation intent and native owner.
pub async fn stage_created_session_relationships_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session_doc_id: &str,
    agent_doc_id: &str,
    target: &identity::Did,
) -> Result<()> {
    stage_session_relationships_in_txn(txn, session_doc_id, agent_doc_id, target).await?;
    let doc = escape_graphql_string(session_doc_id);
    let response = txn.execute_client_signed_update(&format!(
        r#"mutation($input: AgentSessionMutationInputArg!) {{ update_AgentSession(filter: {{ _docID: {{ _eq: "{doc}" }}, relationships_pending: {{ _eq: true }} }}, input: $input) {{ _docID }} }}"#,
    ), &serde_json::json!({"input": {"relationships_pending": false}}), gents_protocol::schemas::AGENT_SESSION).await?;
    let updated = response["data"]["update_AgentSession"]
        .as_array()
        .context("session relationship completion omitted rows")?;
    anyhow::ensure!(
        updated.len() == 1 && updated[0]["_docID"].as_str() == Some(session_doc_id),
        "session relationship completion was not recorded"
    );
    Ok(())
}

/// The caller verifies that the session was created by this transaction.
pub async fn stage_session_relationships_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session_doc_id: &str,
    agent_doc_id: &str,
    target: &identity::Did,
) -> Result<()> {
    txn.add_resource_relationship(
        "AgentSession",
        session_doc_id,
        "parent",
        "agents",
        agent_doc_id,
    )
    .await?;
    txn.add_actor_relationship("AgentSession", session_doc_id, "working_agent", target)
        .await?;
    txn.add_entity_set_relationship(
        "AgentSession",
        session_doc_id,
        "reader_manager",
        "agents",
        agent_doc_id,
        "administrator",
    )
    .await?;
    Ok(())
}

/// The AgentSession a transaction ensures: its scope and Agent, and what a
/// row it creates records.
pub struct NewAgentSession<'a> {
    pub session_id: &'a str,
    pub node_did: &'a str,
    pub agent_did: &'a str,
    pub requester_did: Option<&'a str>,
    pub title: Option<gents_protocol::session::SessionTitle>,
    pub provenance: Option<gents_protocol::session::SessionProvenance>,
    pub created_at: &'a str,
}

impl NewAgentSession<'_> {
    /// The fields a created session's signed first block holds.
    pub(crate) fn create_input(
        &self,
        agent_doc_id: Option<&str>,
        relationships_pending: bool,
    ) -> serde_json::Value {
        let started_by = self
            .provenance
            .as_ref()
            .and_then(|provenance| provenance.started_by.as_ref());
        serde_json::json!({
            "_agentID": agent_doc_id,
            "session_id": self.session_id, "node_did": self.node_did,
            "requester_did": self.requester_did, "agent_did": self.agent_did,
            "created_at": self.created_at, "title": self.title,
            "relationships_pending": relationships_pending,
            "started_by_node_did": started_by.map(|source| &source.node_did),
            "started_by_session_id": started_by.map(|source| &source.session_id),
            "provenance": self.provenance
        })
    }
}

pub async fn ensure_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session: NewAgentSession<'_>,
) -> Result<bool> {
    ensure_session_with_pending_in_txn(txn, session, true).await
}

pub(crate) async fn ensure_reserved_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session: NewAgentSession<'_>,
) -> Result<bool> {
    ensure_session_with_pending_in_txn(txn, session, false).await
}

/// Complete provenance for a session reserved earlier in this same transaction.
pub(crate) async fn finalize_reserved_runtime_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session_doc: &str,
    request: &gents_protocol::row::AgentRequest,
    provenance: Option<gents_protocol::session::SessionProvenance>,
) -> Result<()> {
    let Some(mut origin) = provenance else {
        return Ok(());
    };
    let session = load_agent_session_row_in_txn(
        txn,
        &request.node_did,
        &request.session_id,
        request.requester_did.as_deref(),
    )
    .await?
    .context("reserved runtime session is unavailable")?;
    anyhow::ensure!(
        session.doc_id == session_doc
            && session.session.agent_did == request.agent_did
            && session.session.provenance.is_none(),
        "reserved runtime session binding changed"
    );
    origin.started_by = crate::session::origin::verified_starter_in_txn(
        txn,
        &origin,
        &request.node_did,
        &request.session_id,
        request.requester_did.as_deref(),
        &request.agent_did,
    )
    .await?;
    anyhow::ensure!(
        origin.started_by.is_none(),
        "reserved runtime session cannot change immutable starter indices"
    );
    origin.creation_receipt = crate::session::origin::issue_creation_receipt_in_txn(
        txn,
        &request.node_did,
        &request.session_id,
        session_doc,
        request.requester_did.as_deref(),
        &request.agent_did,
        origin.opening_request_doc_id.as_deref(),
    )
    .await?;
    patch_session_in_txn(txn, session_doc, serde_json::json!({"provenance": origin})).await
}

async fn ensure_session_with_pending_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session: NewAgentSession<'_>,
    relationships_pending: bool,
) -> Result<bool> {
    let mut session = session;
    let NewAgentSession {
        session_id,
        node_did,
        agent_did,
        requester_did,
        created_at: now,
        ..
    } = session;
    anyhow::ensure!(
        !session_id.trim().is_empty(),
        "session_id must be non-empty"
    );
    anyhow::ensure!(!node_did.trim().is_empty(), "node_did must be non-empty");
    anyhow::ensure!(!agent_did.trim().is_empty(), "agent_did must be non-empty");
    if let Some(requester_did) = requester_did.map(str::trim) {
        anyhow::ensure!(
            !requester_did.is_empty(),
            "requester_did must be non-empty when present"
        );
    }
    chrono::DateTime::parse_from_rfc3339(now).context("invalid session created_at")?;

    let query = {
        use gents_protocol::document_query::{
            fields::agent_session::Doc, session_scope, Query, Selection,
        };
        Query::select(Selection::owned(SESSION_SCOPE_FIELDS))
            .filter(session_scope::<Doc>(node_did, session_id, requester_did))
            .render()
    };
    let response = txn.run(&query).await?;
    let rows = response
        .get("data")
        .and_then(|data| data.get("AgentSession"))
        .and_then(serde_json::Value::as_array)
        .context("AgentSession query omitted rows")?
        .clone();
    let rows: Vec<serde_json::Value> = rows;
    anyhow::ensure!(
        rows.len() <= 1,
        "session create found duplicate AgentSession rows for session_id={session_id}"
    );

    if let Some(row) = rows.first() {
        let session = decode_session_row(row)?.session;
        validate_agent_session(&session)?;
        anyhow::ensure!(
            session.session_id == session_id,
            "AgentSession scope mismatch: existing session_id={} requested={session_id}",
            session.session_id
        );
        anyhow::ensure!(
            session.node_did == node_did,
            "AgentSession scope mismatch: existing node_did={} requested={node_did}",
            session.node_did
        );
        match (&session.requester_did, requester_did) {
            (Some(existing), Some(requested)) => anyhow::ensure!(
                existing == requested,
                "AgentSession requester scope mismatch: existing={existing} requested={requested}"
            ),
            (Some(existing), None) => anyhow::bail!(
                "AgentSession requester scope mismatch: existing requester scope {existing} \
                 does not match absent scope"
            ),
            (None, Some(requested)) => anyhow::bail!(
                "AgentSession requester scope mismatch: existing absent scope does not match \
                 requester {requested}"
            ),
            (None, None) => {}
        }
        anyhow::ensure!(
            session.agent_did == agent_did,
            "AgentSession agent mismatch: existing={} requested={agent_did}",
            session.agent_did
        );
        return Ok(false);
    }

    if let Some(origin) = session.provenance.as_mut() {
        origin.started_by = crate::session::origin::verified_starter_in_txn(
            txn,
            origin,
            node_did,
            session_id,
            requester_did,
            agent_did,
        )
        .await?;
        origin.creation_receipt = None;
    }

    let agent = gents_documents::read_desired_state_record_in_txn(
        txn,
        gents_store::collection::Collection::Agent,
        node_did,
        agent_did,
    )
    .await?
    .map(|(agent, _)| agent);
    let created = txn.execute_client_signed_create(
        "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
        &serde_json::json!({"input": session.create_input(agent.as_deref(), relationships_pending)}),
        gents_protocol::schemas::AGENT_SESSION,
    ).await?;
    let mut provenance = session.provenance;
    let created = ::query::QueryResponse::success(
        created
            .get("data")
            .context("session create omitted data")?
            .clone(),
    );
    let created_doc =
        gents_store::graphql::single_mutation_document(&created, "create_AgentSession")?;
    if created_doc.is_none() {
        // Revalidate scope through the same preserved-document contract so a
        // colliding writer cannot silently win with a different binding.
        let response = txn.run(&query).await?;
        let rows = response
            .get("data")
            .and_then(|data| data.get("AgentSession"))
            .and_then(serde_json::Value::as_array)
            .context("AgentSession query omitted rows")?
            .clone();
        if rows.len() == 1 {
            let session = decode_session_row(&rows[0])?.session;
            validate_agent_session(&session)?;
            anyhow::ensure!(
                session.session_id == session_id
                    && session.node_did == node_did
                    && session.agent_did == agent_did
                    && session.requester_did.as_deref() == requester_did,
                "AgentSession scope mismatch raced with a concurrent create"
            );
            return Ok(false);
        }
        anyhow::bail!("session create matched no document");
    }
    let doc_id = created_doc
        .and_then(|doc| doc.get("_docID"))
        .and_then(serde_json::Value::as_str)
        .context("created session lacks physical identity")?;
    super::interrupt_marker::create_in_txn(txn, doc_id, node_did, session_id).await?;
    if let Some(origin) = provenance.as_mut() {
        origin.creation_receipt = crate::session::origin::issue_creation_receipt_in_txn(
            txn,
            node_did,
            session_id,
            doc_id,
            requester_did,
            agent_did,
            origin.opening_request_doc_id.as_deref(),
        )
        .await?;
        if origin.creation_receipt.is_some() {
            let mutation = format!("mutation($input: AgentSessionMutationInputArg!) {{update_AgentSession(docID: \"{}\", input: $input) {{_docID}}}}", gents_store::graphql::escape_graphql_string(doc_id));
            let response = txn
                .execute_client_signed_update(
                    &mutation,
                    &serde_json::json!({"input": {"provenance": origin}}),
                    gents_protocol::schemas::AGENT_SESSION,
                )
                .await?;
            let response = ::query::QueryResponse::success(
                response
                    .get("data")
                    .context("session receipt update omitted data")?
                    .clone(),
            );
            anyhow::ensure!(
                gents_store::graphql::single_mutation_document(&response, "update_AgentSession")?
                    .is_some(),
                "session creation receipt was not attached"
            );
        }
    }
    tracing::info!(
        session_id = %session_id,
        node_did = %node_did,
        agent_did = %agent_did,
        created = true,
        "session created"
    );
    Ok(true)
}

pub(crate) async fn reopen_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    now: &str,
) -> Result<bool> {
    let Some(row) = load_agent_session_row_in_txn(txn, node_did, session_id, requester_did).await?
    else {
        anyhow::bail!("reopening session: no AgentSession for session_id={session_id}");
    };
    let session = &row.session;
    anyhow::ensure!(
        session.node_did == node_did,
        "AgentSession scope mismatch: existing node_did={} requested={}",
        session.node_did,
        node_did.trim()
    );
    match (
        session.requester_did.as_deref(),
        requester_did.map(str::trim),
    ) {
        (Some(existing), Some(requested)) => anyhow::ensure!(
            existing == requested,
            "AgentSession requester scope mismatch: existing={existing} requested={requested}"
        ),
        (Some(existing), None) => anyhow::bail!(
            "AgentSession requester scope mismatch: existing requester scope {existing} does \
             not match absent scope"
        ),
        (None, Some(_)) => anyhow::bail!(
            "AgentSession requester scope mismatch: existing absent scope does not match a \
             requester"
        ),
        (None, None) => {}
    }
    let was_closed = session.closed_at.is_some();
    if was_closed {
        patch_session_in_txn(
            txn,
            &row.doc_id,
            serde_json::json!({
                "closed_at": null,
                "observation": touched_observation(&row, now),
            }),
        )
        .await?;
    }
    Ok(was_closed)
}

/// Write the session as a transaction's `TransactionFence.commonWrite`. The
/// store takes a write that changes no value as no write, so the activity time
/// moves forward even where `now` is not later than it.
pub(crate) async fn touch_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    row: &gents_protocol::session::SessionOwnerRow,
    now: &str,
) -> Result<()> {
    let mut observation = touched_observation(row, now);
    let unchanged = row
        .session
        .observation
        .as_ref()
        .is_some_and(|held| held.last_activity_at == observation.last_activity_at);
    if unchanged {
        observation.last_activity_at =
            (chrono::DateTime::parse_from_rfc3339(&observation.last_activity_at)
                .context("invalid session activity time")?
                + chrono::TimeDelta::microseconds(1))
            .to_rfc3339();
    }
    patch_session_in_txn(
        txn,
        &row.doc_id,
        serde_json::json!({ "observation": observation }),
    )
    .await
}

pub async fn close_session_with_access(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    chrono::DateTime::parse_from_rfc3339(&now).context("invalid session closed_at")?;
    // The callback re-reads the session the turn keeps refreshing, skips a
    // closed one and patches from that read, so a confirmed conflict is rebuilt.
    access
        .transact_signed_conflict_rebuild("session.close", move |txn| {
            let now = now.clone();
            Box::pin(async move {
                let Some(row) =
                    load_agent_session_row_in_txn(txn, node_did, session_id, requester_did).await?
                else {
                    anyhow::bail!("closing session: no AgentSession for session_id={session_id}");
                };
                if row.session.closed_at.is_some() {
                    return Ok::<(), anyhow::Error>(());
                }
                patch_session_in_txn(
                    txn,
                    &row.doc_id,
                    serde_json::json!({
                        "closed_at": now,
                        "observation": touched_observation(&row, &now),
                    }),
                )
                .await?;
                tracing::info!(session_id = %session_id, "session closed");
                Ok(())
            })
        })
        .await
}

pub(super) fn touch_activity_value(
    row: &gents_protocol::session::SessionOwnerRow,
    now: &str,
) -> String {
    let old = row
        .session
        .observation
        .as_ref()
        .map(|observation| observation.last_activity_at.clone())
        .unwrap_or_else(|| row.session.created_at.clone());
    match (
        chrono::DateTime::parse_from_rfc3339(&old),
        chrono::DateTime::parse_from_rfc3339(now),
    ) {
        (Ok(old_time), Ok(now_time)) if old_time > now_time => old,
        _ => now.to_string(),
    }
}

pub(super) fn touched_observation(
    row: &gents_protocol::session::SessionOwnerRow,
    now: &str,
) -> gents_protocol::session::SessionObservation {
    gents_protocol::session::SessionObservation {
        recap: row
            .session
            .observation
            .as_ref()
            .and_then(|v| v.recap.clone()),
        reply_preview: row
            .session
            .observation
            .as_ref()
            .and_then(|v| v.reply_preview.clone()),
        last_activity_at: touch_activity_value(row, now),
        preview: row
            .session
            .observation
            .as_ref()
            .and_then(|v| v.preview.clone()),
        latest_request: row
            .session
            .observation
            .as_ref()
            .and_then(|v| v.latest_request.clone()),
    }
}

pub(super) async fn patch_session_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    doc_id: &str,
    input: serde_json::Value,
) -> Result<()> {
    let doc_id = escape_graphql_string(doc_id);
    let mutation = format!(
        r#"mutation($input: AgentSessionMutationInputArg!) {{
        update_AgentSession(docID: "{doc_id}", input: $input) {{ _docID }}
    }}"#
    );
    let response = txn
        .execute_client_signed_update(
            &mutation,
            &serde_json::json!({"input": input}),
            gents_protocol::schemas::AGENT_SESSION,
        )
        .await?;
    anyhow::ensure!(
        response
            .get("data")
            .and_then(|data| data.get("update_AgentSession"))
            .is_some_and(gents_store::graphql::response_has_documents),
        "session patch matched no document"
    );
    Ok(())
}

#[cfg(feature = "embedded-node")]
pub async fn max_sequence_as(
    node: &std::sync::Arc<EmbeddedNode>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    actor: Option<::identity::Did>,
) -> Result<u32> {
    gents_store::config_client::ensure_runtime_path_actor(
        node,
        node_did,
        gents_store::config_client::RuntimePath::SessionResume,
        actor.as_ref().map(::identity::Did::as_str),
    )?;
    gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        actor,
        "session.max_sequence",
        |txn| {
            Box::pin(
                async move { max_sequence_in_txn(txn, session_id, node_did, requester_did).await },
            )
        },
    )
    .await
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn max_sequence(
    node: &std::sync::Arc<EmbeddedNode>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<u32> {
    gents_store::config_client::ConfigAccess::transact_local_readonly(
        node,
        None,
        "session.max_sequence",
        |txn| {
            Box::pin(
                async move { max_sequence_in_txn(txn, session_id, node_did, requester_did).await },
            )
        },
    )
    .await
}

pub(super) async fn max_sequence_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<u32> {
    let scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    let response = txn.execute(&format!(r#"{{ AgentMessage(filter: {{ {scope} }}, order: {{sequence: DESC}}, limit: 1) {{ sequence }} }}"#)).await?;
    let rows = response
        .get("data")
        .and_then(|data| data.get("AgentMessage"))
        .and_then(serde_json::Value::as_array)
        .context("message sequence query omitted rows")?;
    match rows.first() {
        None => Ok(0),
        Some(row) => u32::try_from(
            row.get("sequence")
                .and_then(serde_json::Value::as_u64)
                .context("message sequence is invalid")?,
        )
        .context("message sequence exceeds u32"),
    }
}

/// Plain keyset pagination over pending sessions so the planner selects the
/// `relationships_pending` index instead of walking `node_did` with a cursor.
async fn pending_session_doc_ids_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    filter: &str,
) -> Result<Vec<String>> {
    const PAGE: usize = 64;
    let mut ids: Vec<String> = Vec::new();
    loop {
        let seek = if ids.is_empty() {
            String::new()
        } else {
            let excluded = ids
                .iter()
                .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
                .collect::<Vec<_>>()
                .join(", ");
            format!(r#", _docID: {{ _nin: [{excluded}] }}"#)
        };
        let response = txn
            .execute(&format!(
                r#"{{ AgentSession(filter: {{ {filter}{seek} }}, order: [{{ _docID: ASC }}], limit: {limit}) {{ _docID }} }}"#,
                limit = PAGE + 1
            ))
            .await?;
        let mut page = response
            .pointer("/data/AgentSession")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .context("session relationship recovery page omitted rows")?;
        let more = page.len() > PAGE;
        page.truncate(PAGE);
        let mut advanced = false;
        for row in page {
            let doc_id = row["_docID"]
                .as_str()
                .context("session recovery row lacks document ID")?;
            ids.push(doc_id.to_owned());
            advanced = true;
        }
        if !more || !advanced {
            return Ok(ids);
        }
    }
}

pub async fn recover_agent_session_relationships_with_access(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    agent: &identity::Did,
) -> Result<usize> {
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(agent.as_str()),
        "session recovery actor differs from access actor"
    );
    let agent_did = agent.to_string();
    let pending = access.transact_readonly("session.recover_relationships", |txn| {
        let agent_did = &agent_did;
        Box::pin(async move {
            let filter = format!(
                r#"node_did: {{ _eq: "{}" }}, agent_did: {{ _eq: "{}" }}, relationships_pending: {{ _eq: true }}"#,
                escape_graphql_string(node_did), escape_graphql_string(agent_did),
            );
            let row_ids = pending_session_doc_ids_in_txn(txn, &filter).await?;
            if row_ids.is_empty() {
                return Ok::<_, anyhow::Error>((String::new(), Vec::new()));
            }
            let (agent_doc, _) = gents_documents::read_desired_state_record_in_txn(
                txn, gents_store::collection::Collection::Agent, node_did, agent_did,
            ).await?.context("selected agent is unavailable for session relationship recovery")?;
            let mut pending = Vec::new();
            for chunk in row_ids.chunks(64) {
                let ids: Vec<String> = chunk.to_vec();
                let owners = txn.document_owners("AgentSession", &ids).await?;
                anyhow::ensure!(owners.len() == ids.len(), "session ownership observation is incomplete");
                for owner in owners {
                    if ids.contains(&owner.doc_id) && owner.visible
                        && owner.owner.as_ref().is_some_and(|did| did.as_str() == agent_did)
                    {
                        pending.push(owner.doc_id);
                    }
                }
            }
            Ok::<_, anyhow::Error>((agent_doc, pending))
        })
    }).await?;
    for doc_id in &pending.1 {
        grant_created_session_relationships(access, doc_id, &pending.0, &agent_did).await?;
    }
    Ok(pending.1.len())
}

#[cfg(test)]
mod relationship_publication_tests {
    use super::*;
    use gents_store::config_client::{ConfigAccess, NodePermission};
    use gents_store::identity::NodeIdentity;

    #[nuclei::test]
    async fn authorized_noncreator_can_use_completed_but_cannot_publish_pending_session() {
        let db = gents_store::test_support::TestStore::start(
            "authorized-noncreator-session",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let node = db.node.clone();
        let node_identity =
            gents_store::test_support::held_runtime_identity(db.node_identity.did());
        // Sessions are published by Agents, so the creator and collaborator are
        // Agent identities with managed signers derived from the runtime root.
        let creator_binding =
            gents_store::identity::provision_agent_identity(&node_identity).unwrap();
        let creator =
            gents_store::identity::resolve_agent_identity(&node_identity, &creator_binding)
                .unwrap();
        let collaborator_binding =
            gents_store::identity::provision_agent_identity(&node_identity).unwrap();
        let collaborator =
            gents_store::identity::resolve_agent_identity(&node_identity, &collaborator_binding)
                .unwrap();
        let admin = ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(node_identity.did()).unwrap(),
        );
        let creator_did = identity::Did::new(creator.did()).unwrap();
        let collaborator_did = identity::Did::new(collaborator.did()).unwrap();
        for permission in [
            NodePermission::CollectionGet,
            NodePermission::DocumentRead,
            NodePermission::DocumentUpdate,
            NodePermission::DacRelationAdd,
        ] {
            admin
                .grant_node_permission(&creator_did, permission)
                .await
                .unwrap();
        }
        for permission in [NodePermission::CollectionGet, NodePermission::DocumentRead] {
            admin
                .grant_node_permission(&collaborator_did, permission)
                .await
                .unwrap();
        }
        let owner =
            ConfigAccess::local_managed_agent(node.clone(), creator_did.clone(), creator.as_ref())
                .unwrap();
        let other = ConfigAccess::local_managed_agent(
            node.clone(),
            collaborator_did.clone(),
            collaborator.as_ref(),
        )
        .unwrap();
        // The runtime owner registers Agent configuration; the creator Agent only
        // publishes its own sessions.
        let agent = admin.write("test.session_relationship_agent", &format!(
            r#"mutation {{ create_Agent(input: {{ node_did: "{}", agent_did: "{}", creation_nonce: "{}", inference_profile_id: "profile", enabled: true }}) {{ _docID }} }}"#,
            node_identity.did(), creator.did(), creator_binding.creation_nonce,
        )).await.unwrap();
        let agent_doc = gents_store::graphql::created_doc_id(&agent, "Agent").unwrap();
        admin
            .add_actor_relationship("Agent", &agent_doc, "reader", &collaborator_did)
            .await
            .unwrap();
        admin
            .add_actor_relationship("Agent", &agent_doc, "session_writer", &creator_did)
            .await
            .unwrap();
        let session = owner.write("test.session_relationship_session", &gents_store::test_support::filed_rows_as(&owner, &format!(
            r#"mutation {{ create_AgentSession(input: {{ node_did: "{}", session_id: "child", requester_did: "{}", agent_did: "{}", relationships_pending: false, created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#,
            node_identity.did(), creator.did(), creator.did(),
        )).await).await.unwrap();
        let session_doc = gents_store::graphql::created_doc_id(&session, "AgentSession").unwrap();
        gents_store::test_support::relationships::actor_in_txn(
            &owner,
            "AgentSession",
            &session_doc,
            "reader",
            &collaborator_did,
            false,
        )
        .await
        .unwrap();

        grant_created_session_relationships(&other, &session_doc, &agent_doc, creator.did())
            .await
            .unwrap();
        owner.write("test.session_relationship_pending", &format!(
            r#"mutation {{ update_AgentSession(docID: "{}", input: {{ relationships_pending: true }}) {{ _docID }} }}"#,
            escape_graphql_string(&session_doc),
        )).await.unwrap();
        assert!(grant_created_session_relationships(
            &other,
            &session_doc,
            &agent_doc,
            creator.did()
        )
        .await
        .is_err());
        let current = owner.execute(&format!(r#"{{ AgentSession(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ relationships_pending }} }}"#, escape_graphql_string(&session_doc))).await.unwrap();
        assert_eq!(
            current["data"]["AgentSession"][0]["relationships_pending"],
            true
        );
        node.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod invoke_session_isolation_tests {
    use gents_store::node_scope::ContextCalls as _;
    use std::sync::Arc;

    use gents_store::config_client::{ConfigAccess, NodePermission};
    use gents_store::identity::NodeIdentity;

    async fn create_session(
        access: &ConfigAccess,
        session: &str,
        target_doc: &str,
        node_did: &str,
        target_did: &str,
    ) -> anyhow::Result<String> {
        access.transact_write("test.invoke.session", |txn| Box::pin(async move {
            let result = txn.execute_with_variables(
                "mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                &serde_json::json!({"input":gents_store::test_support::filed_input_in_txn(txn, "AgentSession", serde_json::json!({"node_did":node_did, "session_id":session,
                    "requester_did":txn.actor_did(), "agent_did":target_did})).await}),
            ).await?;
            let doc = gents_store::graphql::created_doc_id(&result, "AgentSession")?;
            super::stage_session_relationships_in_txn(txn, &doc, target_doc, &identity::Did::new(target_did)?).await?;
            Ok::<_, anyhow::Error>(doc)
        })).await
    }

    type CheckKey<'a> = (&'a str, &'a str, &'a str, &'a str, u64);

    async fn visible(access: &ConfigAccess, doc: &str) -> anyhow::Result<bool> {
        let doc = gents_store::graphql::escape_graphql_string(doc);
        let response = access
            .execute(&format!(
                "{{ AgentSession(filter: {{_docID: {{_eq: \"{doc}\"}}}}) {{_docID}} }}"
            ))
            .await?;
        Ok(response["data"]["AgentSession"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1))
    }

    #[nuclei::test]
    async fn invoke_only_agent_creates_own_session_without_access_to_other_sessions(
    ) -> anyhow::Result<()> {
        let mut observed: Vec<(CheckKey, bool)> = Vec::new();
        let directory = tempfile::tempdir()?;
        let root_path = directory.path().join("root");
        let root = gents_store::identity::KeyIdentity::load_or_create(&root_path, None)?;
        let key = gents_store::identity::load_file_identity(&root_path)?.private_key_bytes();
        let caller_binding = gents_store::identity::provision_agent_identity(&root)?;
        let target_binding = gents_store::identity::provision_agent_identity(&root)?;
        let caller = gents_store::identity::resolve_agent_identity(&root, &caller_binding)?;
        let target = gents_store::identity::resolve_agent_identity(&root, &target_binding)?;
        let node = Arc::new(
            defra_node::Node::builder()
                .with_node_identity_did(root.did())
                .with_node_acp_owner(root.did().to_owned())
                .with_signing_key(defra_node::SigningKey::Ed25519(key))
                .build()
                .await?,
        );
        let root_context =
            defra_core::RequestContext::default().with_identity(Some(root.did().to_owned()));
        let policy = node
            .add_dac_policy_with_counter_as(
                &root_context,
                gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
                0,
            )
            .await?;
        let policy_id = gents_protocol::schemas::HomePolicyIds::node_store()
            .id(gents_protocol::schemas::BuiltInPolicy::Household);
        node.add_collection_as(
            &root_context,
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::AGENT)
                .replace(policy_id, &policy),
        )
        .await?;
        node.add_collection_as(
            &root_context,
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::AGENT_SESSION)
                .replace(policy_id, &policy),
        )
        .await?;
        let owner = ConfigAccess::local_as(node.clone(), identity::Did::new(root.did())?);
        for actor in [caller.did(), target.did()] {
            for permission in [
                NodePermission::DocumentRead,
                NodePermission::DocumentUpdate,
                NodePermission::CollectionGet,
                NodePermission::DacRelationAdd,
                NodePermission::DacRelationDelete,
            ] {
                owner
                    .grant_node_permission(&identity::Did::new(actor)?, permission)
                    .await?;
            }
        }
        let caller_access = ConfigAccess::local_managed_agent(
            node.clone(),
            caller.did().parse()?,
            caller.as_ref(),
        )?;
        let target_access = ConfigAccess::local_managed_agent(
            node.clone(),
            target.did().parse()?,
            target.as_ref(),
        )?;
        let target_doc = owner.transact_write("test.invoke.target", |txn| Box::pin(async {
            let caller_result = txn.execute_with_variables(
                "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                &serde_json::json!({"input":{"node_did":root.did(), "agent_did":caller.did(), "creation_nonce":caller_binding.creation_nonce, "enabled":true}}),
            ).await?;
            gents_store::graphql::created_doc_id(&caller_result, "Agent")?;
            let result = txn.execute_with_variables(
                "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                &serde_json::json!({"input":{"node_did":root.did(), "agent_did":target.did(), "creation_nonce":target_binding.creation_nonce, "enabled":true}}),
            ).await?;
            let doc = gents_store::graphql::created_doc_id(&result, "Agent")?;
            txn.add_actor_relationship("Agent", &doc, "session_writer", &identity::Did::new(caller.did())?).await?;
            txn.add_actor_relationship("Agent", &doc, "executor", &identity::Did::new(target.did())?).await?;
            Ok::<_, anyhow::Error>(doc)
        })).await?;
        let invoke = owner
            .transact_readonly("test.invoke.permission", |txn| {
                let target_doc = &target_doc;
                let caller = &caller;
                Box::pin(async move {
                    txn.observe_document_access(
                        &identity::Did::new(caller.did())?,
                        "Agent",
                        std::slice::from_ref(target_doc),
                        defra_node::DocumentAccessMode::Named {
                            permission: "invoke".into(),
                            node_permission: acp::nac::NodePermission::DocumentUpdate,
                        },
                    )
                    .await
                    .map_err(anyhow::Error::from)
                })
            })
            .await?;
        observed.push((
            ("agent", "agents", "sibling", "invoke", 0),
            matches!(
                invoke.as_slice(),
                [defra_node::DocumentAccessDecision::Visible]
            ),
        ));
        let existing = create_session(
            &owner,
            "other-session",
            &target_doc,
            root.did(),
            target.did(),
        )
        .await?;
        let child = create_session(
            &caller_access,
            "own-child",
            &target_doc,
            root.did(),
            target.did(),
        )
        .await?;
        observed.push((
            ("agent", "sessions", "sibling-session", "read", 0),
            visible(&caller_access, &existing).await?,
        ));
        observed.push((
            ("agent", "sessions", "nested-session", "read", 0),
            visible(&caller_access, &child).await?,
        ));
        observed.push((
            ("sibling", "sessions", "sibling-session", "read", 0),
            visible(&target_access, &existing).await?,
        ));
        // A taken session ID is refused to whoever asks second, who neither
        // joins the session holding it nor learns whose it is.
        let taken = create_session(
            &caller_access,
            "other-session",
            &target_doc,
            root.did(),
            target.did(),
        )
        .await
        .expect_err("one node holds a session ID once");
        assert!(!format!("{taken:#}").contains(&existing), "{taken:#}");
        assert!(!visible(&caller_access, &existing).await?);
        let caller_did = identity::Did::new(caller.did())?;
        owner
            .add_actor_relationship("AgentSession", &existing, "reader", &caller_did)
            .await?;
        observed.push((
            ("agent", "sessions", "sibling-session", "read", 1),
            visible(&caller_access, &existing).await?,
        ));
        owner
            .delete_actor_relationship("AgentSession", &existing, "reader", &caller_did)
            .await?;
        observed.push((
            ("agent", "sessions", "sibling-session", "read", 2),
            visible(&caller_access, &existing).await?,
        ));
        let denied = caller_access.write("test.invoke.unrelated_update", &format!(
            "mutation {{ update_AgentSession(docID: \"{}\", input: {{archived_at: \"2026-01-01T00:00:00Z\"}}) {{_docID}} }}",
            gents_store::graphql::escape_graphql_string(&existing),
        )).await;
        let applied = denied
            .as_ref()
            .ok()
            .and_then(|v| v["data"]["update_AgentSession"].as_array())
            .is_some_and(|rows| !rows.is_empty());
        observed.push((
            ("agent", "sessions", "sibling-session", "update", 0),
            applied,
        ));
        let unchanged = owner
            .execute(&format!(
                "{{ AgentSession(filter: {{_docID: {{_eq: \"{}\"}}}}) {{archived_at}} }}",
                gents_store::graphql::escape_graphql_string(&existing),
            ))
            .await?;
        let rows = unchanged["data"]["AgentSession"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("owner session query omitted rows"))?;
        assert_eq!(rows.len(), 1);
        assert!(rows[0]["archived_at"].is_null());
        let existing_owner = owner
            .transact_readonly("test.invoke.existing_owner", |txn| {
                let existing = &existing;
                Box::pin(async move {
                    txn.document_owners("AgentSession", std::slice::from_ref(existing))
                        .await
                        .map_err(anyhow::Error::from)
                })
            })
            .await?;
        assert_eq!(
            existing_owner[0].owner.as_ref().map(|did| did.as_str()),
            Some(root.did())
        );
        let owners = caller_access
            .transact_readonly("test.invoke.child_owner", |txn| {
                let child = &child;
                Box::pin(async move {
                    txn.document_owners("AgentSession", std::slice::from_ref(child))
                        .await
                        .map_err(anyhow::Error::from)
                })
            })
            .await?;
        assert_eq!(
            owners[0].owner.as_ref().map(|did| did.as_str()),
            Some(caller.did())
        );
        for case in gents_lean_vocab::families::household_invoke_session_check::cases() {
            let check = &case.input;
            let key = (
                check.role.as_str(),
                check.resource.as_str(),
                check.id.as_str(),
                check.permission.as_str(),
                check.occurrence,
            );
            let allowed = observed
                .iter()
                .find(|(observed, _)| *observed == key)
                .map(|(_, allowed)| *allowed)
                .unwrap_or_else(|| panic!("{check:?} was not observed"));
            case.check(Some(allowed));
        }
        node.shutdown().await?;
        Ok(())
    }
}
