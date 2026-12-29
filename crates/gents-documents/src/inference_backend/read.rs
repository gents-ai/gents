use super::{InferenceBackend, InferenceBackendMetadata};
use crate::desired_state::projection::canonical_struct_fields;
use crate::desired_state::read::{list_records, read_record};
use anyhow::{Context, Result};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigApplyTxn;

pub async fn load_inference_backend_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    backend_id: &str,
) -> Result<Option<InferenceBackend>> {
    read_record(txn, Collection::InferenceBackend, node_did, backend_id)
        .await?
        .map(|(_, value)| serde_json::from_value(value).context("decoding scoped InferenceBackend"))
        .transpose()
}

pub async fn list_inference_backends_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
) -> Result<Vec<InferenceBackend>> {
    list_records(
        txn,
        Collection::InferenceBackend,
        node_did,
        canonical_struct_fields::<InferenceBackendMetadata>()?,
        |doc_id, _, row| {
            let mut metadata: InferenceBackendMetadata = serde_json::from_value(row)?;
            metadata.physical_doc_id = Some(doc_id.to_owned());
            Ok(metadata.into_backend()?)
        },
    )
    .await
}
