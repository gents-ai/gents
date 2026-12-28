use gents_observe::client_operations::manage::inference::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_test_support::ServedRuntimeHome;
    use anyhow::Result;
    use gents_documents::patch::SelfConfigTarget;
    use gents_documents::{BackendModelCatalog, InferenceBackend, InferenceProfile};
    use gents_protocol::operations::document::DocumentDeleteError;
    use gents_session::operations::document::delete;
    use gents_store::config_client::ConfigAccess;
    use serde_json::json;

    async fn observation(
        access: &ConfigAccess,
        node_did: &str,
        backend_id: &str,
    ) -> Result<Option<gents_documents::InferenceBackendObservation>> {
        access
            .transact_readonly("test.backend.observation", |txn| {
                Box::pin(async move {
                    gents_inference::backends::registry::lookup_backend_observation_in_txn(
                        txn, node_did, backend_id,
                    )
                    .await
                })
            })
            .await
    }

    #[nuclei::test]
    async fn backend_save_preserves_catalog_and_scoped_delete_rejects_retained_profile(
    ) -> Result<()> {
        let runtime = ServedRuntimeHome::start().await;
        let access = runtime.user_access();
        let other_owner = runtime.publish_foreign_node().await;
        let mut backend: InferenceBackend = serde_json::from_value(json!({
            "node_did":runtime.node_did(), "backend_id":"shared", "name":"Backend",
            "provider_kind":"OpenAiCompatible", "endpoint":"http://localhost:8000/v1",
            "auth":{"kind":"unauthenticated"}
        }))?;
        upsert_inference_backend_on(&access, &backend).await?;
        let mut other = backend.clone();
        other.node_did = other_owner;
        upsert_inference_backend_on(&access, &other).await?;
        let catalog: BackendModelCatalog = serde_json::from_value(json!({
            "node_did": null,
            "observed_at": "2026-09-10T00:00:00Z",
            "models": [{"model_name": "model"}],
        }))?;
        // Catalog discovery is the runtime's own observation.
        runtime
            .runtime_access()
            .transact_write("test.catalog", |txn| {
                let backend = &backend;
                let catalog = catalog.clone();
                Box::pin(async move {
                    gents_inference::backends::registry::record_model_catalog_in_txn(
                        txn, backend, catalog,
                    )
                    .await
                })
            })
            .await?;
        backend.name = "Renamed".into();
        upsert_inference_backend_on(&access, &backend).await?;
        let retained = observation(&access, &backend.node_did, &backend.backend_id).await?;
        assert_eq!(retained.unwrap().catalogs, vec![catalog]);
        let profile: InferenceProfile = serde_json::from_value(json!({
            "node_did":backend.node_did, "profile_id":"profile", "backend_id":"shared", "model_name":"model"
        }))?;
        gents_documents::write_inference_profile_document(
            &access,
            &profile,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await?;
        assert!(matches!(
            delete(
                &access,
                &backend.node_did,
                SelfConfigTarget::InferenceBackend,
                "shared"
            )
            .await,
            Err(DocumentDeleteError::StillReferenced { .. })
        ));
        delete(
            &access,
            &other.node_did,
            SelfConfigTarget::InferenceBackend,
            "shared",
        )
        .await?;
        assert!(matches!(
            delete(
                &access,
                &other.node_did,
                SelfConfigTarget::InferenceBackend,
                "shared"
            )
            .await,
            Err(DocumentDeleteError::TargetMissing { .. })
        ));
        assert!(observation(&access, &backend.node_did, "shared")
            .await?
            .is_some());
        runtime.shutdown().await;
        Ok(())
    }
}
