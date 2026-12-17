use anyhow::Result;
use gents_documents::InferenceBackend;
use gents_inference::operations::{self, OperationFailure};
use gents_protocol::operations::inference::{
    DocumentWrite, InferenceDocument, InferenceOperationError, WriteMode,
};
use gents_store::config_client::ConfigAccess;

pub(super) fn refusal(
    error: InferenceOperationError,
    document: InferenceDocument,
    verb: &'static str,
) -> anyhow::Error {
    let next = error.recovery(document, verb);
    gents_store::client_error::inference_operation_failure(error, next)
}

pub(super) fn operation_failure(
    failure: OperationFailure,
    document: InferenceDocument,
    verb: &'static str,
) -> anyhow::Error {
    match failure {
        OperationFailure::Operation(error) => refusal(error, document, verb),
        OperationFailure::Other(error) => error,
    }
}

pub(super) fn put_write(
    document: InferenceDocument,
    value: &serde_json::Value,
    mode: WriteMode,
) -> Result<(String, DocumentWrite)> {
    operations::whole_document_write(document, value, mode)
        .map_err(|error| refusal(error, document, "update"))
}

pub(super) async fn put_document(
    access: &ConfigAccess,
    document: InferenceDocument,
    value: &serde_json::Value,
) -> Result<Vec<String>> {
    let (node_did, write) = put_write(document, value, WriteMode::Put)?;
    let receipt = operations::write(access, &node_did, &write)
        .await
        .map_err(|error| refusal(error, document, "update"))?;
    Ok(receipt.warnings)
}

pub(super) async fn remove_document(
    access: &ConfigAccess,
    document: InferenceDocument,
    node_did: &str,
    id: &str,
) -> Result<usize> {
    let receipt = operations::remove(access, node_did, document, id)
        .await
        .map_err(|error| refusal(error, document, "remove"))?;
    Ok(usize::from(receipt.removed))
}

pub async fn upsert_inference_backend_on(
    access: &ConfigAccess,
    document: &InferenceBackend,
) -> Result<()> {
    put_document(
        access,
        InferenceDocument::Backend,
        &serde_json::to_value(document)?,
    )
    .await?;
    Ok(())
}

pub async fn delete_inference_backend_on(
    access: &ConfigAccess,
    node_did: &str,
    id: &str,
) -> Result<usize> {
    remove_document(access, InferenceDocument::Backend, node_did, id).await
}
