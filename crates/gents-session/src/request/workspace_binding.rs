use anyhow::{Context as _, Result};

/// Pending terminal paths can encounter malformed request rows. Cleanup
/// requires the complete binding tuple from the winning update, but absent
/// provenance must not prevent rejection by physical document ID.
pub async fn release_terminal_writer_binding(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request: &serde_json::Value,
) -> Result<()> {
    let string = |field: &str| request[field].as_str();
    let (Some(doc_id), Some(request_id)) = (
        string("_docID").filter(|value| !value.trim().is_empty()),
        string("request_id").filter(|value| !value.trim().is_empty()),
    ) else {
        return Ok(());
    };
    release_optional_writer_binding_in_txn(
        txn,
        doc_id,
        request_id,
        string("workspace_id"),
        string("workspace_owner_node_did"),
    )
    .await
}

pub async fn release_optional_writer_binding_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request_doc_id: &str,
    request_id: &str,
    workspace_id: Option<&str>,
    owner: Option<&str>,
) -> Result<()> {
    let (Some(workspace_id), Some(owner)) = (
        workspace_id.filter(|value| !value.trim().is_empty()),
        owner.filter(|value| !value.trim().is_empty()),
    ) else {
        return Ok(());
    };
    release_writer_binding_in_txn(txn, request_doc_id, request_id, workspace_id, owner).await
}

/// Releases the request's active binding as the transaction's actor, whose
/// signed update names one document. An actor who may not read the workspace's
/// bindings releases none: the next exclusive admission releases the exclusive
/// binding of a request that ended, but a read-only one stays.
pub async fn release_writer_binding_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    request_doc_id: &str,
    request_id: &str,
    workspace_id: &str,
    owner: &str,
) -> Result<()> {
    let binding_id = crate::workspace::binding_id_for(workspace_id, request_id);
    let active = {
        use gents_protocol::document_query::{
            fields::workspace_binding as fields, Filter, Query, Selection,
        };
        Query::select(Selection::doc_id())
            .filter(Filter::eq(fields::OWNER_NODE_DID, owner))
            .filter(Filter::eq(fields::BINDING_ID, binding_id.as_str()))
            .filter(Filter::eq(fields::WORKSPACE_ID, workspace_id))
            .filter(Filter::eq(fields::REQUEST_ID, request_id))
            .filter(Filter::eq(fields::REQUEST_DOC_ID, request_doc_id))
            .filter(Filter::eq(fields::LIFECYCLE_STATE, "active"))
            .render()
    };
    let response = txn.run(&active).await?;
    let data = response["data"]
        .as_object()
        .context("active workspace binding query omitted data")?;
    let Some(bindings) = data.get("WorkspaceBinding") else {
        return Ok(());
    };
    let bindings = bindings
        .as_array()
        .context("active workspace binding query returned no row list")?;
    anyhow::ensure!(
        bindings.len() <= 1,
        "duplicate active workspace bindings for binding_id={binding_id}"
    );
    let Some(binding) = bindings.first() else {
        return Ok(());
    };
    let doc_id = binding["_docID"]
        .as_str()
        .context("active workspace binding is missing _docID")?;
    let response = txn
        .execute_client_signed_update(
            &format!(
                r#"mutation($input: WorkspaceBindingMutationInputArg!) {{ update_WorkspaceBinding(filter: {{ _docID: {{ _eq: "{}" }}, lifecycle_state: {{ _eq: "active" }} }}, input: $input) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(doc_id)
            ),
            &serde_json::json!({"input": {"lifecycle_state": "released"}}),
            gents_protocol::schemas::WORKSPACE_BINDING,
        )
        .await?;
    anyhow::ensure!(
        gents_store::graphql::mutation_documents(&response, "update_WorkspaceBinding")?
            .is_some_and(|rows| rows.len() == 1),
        "workspace binding {doc_id} was not released"
    );
    Ok(())
}
