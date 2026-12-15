#[cfg(test)]
use gents_documents::list_inference_profiles_in_txn;
pub use gents_observe::client_operations::manage::profile::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_test_support::ServedRuntimeHome;
    use anyhow::Result;
    use gents_documents::{read_desired_state_record_in_txn, InferenceProfile};
    use gents_store::collection::Collection;
    use serde_json::json;

    #[nuclei::test]
    async fn model_selection_preserves_shared_consumers_and_reuses_profiles() -> Result<()> {
        let runtime = ServedRuntimeHome::start().await;
        let owner = runtime.node_did();
        let access = runtime.user_access();
        let first = runtime.provision_agent().await;
        let second = runtime.provision_agent().await;
        let (first_did, second_did) = (first.agent_did.as_str(), second.agent_did.as_str());
        let backend = serde_json::from_value(json!({
            "node_did":owner,"backend_id":"backend","name":"Backend",
            "provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1",
            "auth":{"kind":"unauthenticated"}
        }))?;
        gents_documents::write_inference_backend_document(
            &access,
            &backend,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await?;
        let original: InferenceProfile = serde_json::from_value(json!({
            "node_did":owner,"profile_id":"shared","backend_id":"backend",
            "model_name":"original","reasoning_effort":"high",
            "context_window":64000,"max_output_tokens":100,"tags":["retained"]
        }))?;
        upsert_inference_profile_on(&access, &original).await?;
        for (id, binding) in [("first", &first), ("second", &second)] {
            let agent = serde_json::from_value(json!({
                "node_did":owner,"agent_did":binding.agent_did,"creation_nonce":binding.creation_nonce,
                "inference_profile_id":"shared","display_name":id,"tags":["preserved"]
            }))?;
            super::super::upsert_agent_on(&access, &agent).await?;
        }
        let selected = select_agent_model_on(
            &access,
            owner,
            first_did,
            "backend",
            "replacement",
            None,
            None,
        )
        .await?;
        assert_ne!(selected.profile_id, original.profile_id);
        assert_eq!(selected.context_window, original.context_window);
        assert_eq!(selected.max_output_tokens, original.max_output_tokens);
        assert_eq!(selected.tags, original.tags);
        assert_eq!(
            select_agent_model_on(
                &access,
                owner,
                first_did,
                "backend",
                "replacement",
                None,
                None,
            )
            .await?,
            selected
        );
        assert!(select_agent_model_on(
            &access,
            owner,
            first_did,
            "missing-backend",
            "rejected",
            None,
            None,
        )
        .await
        .is_err());
        assert!(select_agent_model_on(
            &access,
            "did:test:other",
            first_did,
            "backend",
            "replacement",
            None,
            None,
        )
        .await
        .is_err());
        access
            .transact_write("test.model.inspect", |txn| {
                let selected = &selected;
                let original = &original;
                Box::pin(async move {
                    let profiles = list_inference_profiles_in_txn(txn, owner).await?;
                    assert_eq!(profiles.len(), 2);
                    assert!(profiles.contains(original));
                    for (id, agent_did, expected) in [
                        ("first", first_did, selected.profile_id.as_str()),
                        ("second", second_did, "shared"),
                    ] {
                        let (_, agent) = read_desired_state_record_in_txn(
                            txn,
                            Collection::Agent,
                            owner,
                            agent_did,
                        )
                        .await?
                        .unwrap();
                        assert_eq!(agent["inference_profile_id"], expected);
                        assert_eq!(agent["display_name"], id);
                        assert_eq!(agent["tags"], json!(["preserved"]));
                    }
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        assert_eq!(
            select_agent_model_on(
                &access,
                owner,
                first_did,
                "backend",
                "original",
                Some(gents_documents::inference_defaults::ReasoningEffort::High),
                None,
            )
            .await?,
            original
        );
        let fast = select_agent_model_on(
            &access,
            owner,
            first_did,
            "backend",
            "original",
            Some(gents_documents::inference_defaults::ReasoningEffort::High),
            Some(gents_inference::resolved::ServiceTier::Fast),
        )
        .await?;
        assert_eq!(
            fast.service_tier,
            Some(gents_inference::resolved::ServiceTier::Fast)
        );
        assert_ne!(fast.profile_id, original.profile_id);
        assert_eq!(
            select_agent_model_on(
                &access,
                owner,
                first_did,
                "backend",
                "original",
                Some(gents_documents::inference_defaults::ReasoningEffort::High),
                Some(gents_inference::resolved::ServiceTier::Fast),
            )
            .await?,
            fast
        );
        let standard = select_agent_model_on(
            &access,
            owner,
            first_did,
            "backend",
            "original",
            Some(gents_documents::inference_defaults::ReasoningEffort::High),
            Some(gents_inference::resolved::ServiceTier::Default),
        )
        .await?;
        assert_eq!(
            standard.service_tier,
            Some(gents_inference::resolved::ServiceTier::Default)
        );
        let unsupported = serde_json::from_value(json!({
            "node_did":owner,"backend_id":"unsupported","name":"Unsupported",
            "provider_kind":"AnthropicApiKey","endpoint":"https://api.anthropic.com/v1",
            "auth":{"kind":"api_key","key":"fixture"}
        }))?;
        gents_documents::write_inference_backend_document(
            &access,
            &unsupported,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await?;
        assert!(select_agent_model_on(
            &access,
            owner,
            first_did,
            "unsupported",
            "original",
            None,
            Some(gents_inference::resolved::ServiceTier::Fast),
        )
        .await
        .is_err());
        assert_eq!(
            select_agent_model_on(
                &access,
                owner,
                first_did,
                "backend",
                "original",
                Some(gents_documents::inference_defaults::ReasoningEffort::High),
                Some(gents_inference::resolved::ServiceTier::Default),
            )
            .await?,
            standard
        );
        assert_eq!(
            select_agent_model_on(
                &access,
                owner,
                second_did,
                "backend",
                "original",
                Some(gents_documents::inference_defaults::ReasoningEffort::High),
                None,
            )
            .await?,
            original
        );
        runtime.shutdown().await;
        Ok(())
    }

    #[nuclei::test]
    async fn select_agent_model_on_preserves_tenant_scope_on_write_back() -> Result<()> {
        use gents_documents::test_support::SignedHome;
        use gents_documents::{
            apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan,
        };

        let home = SignedHome::start(
            "tenant-select-agent-model",
            gents_store::node_extension::Extensions::none(),
        )
        .await;
        let owner = home.node_did().to_owned();
        let (_owner_a, owner_a_access, _tenant_a) = home
            .create_tenant_with_shared_backend(
                "tenant-a",
                "backend",
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await?;

        let binding = home.provision_agent().await;
        let agent = binding.agent_did.as_str();
        let node_profile = json!({
            "node_did": owner,
            "profile_id": "node-target-model",
            "backend_id": "backend",
            "model_name": "next-model"
        });
        let node_plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: Collection::InferenceProfile,
            add: node_profile.clone(),
            update: node_profile,
        }])?;
        home.user_access
            .transact_write("test.tenant_profile_select.seed_node", |txn| {
                let plan = &node_plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await?;
        let tenant_docs = vec![
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": owner,
                    "tenant_id": "tenant-a",
                    "profile_id": "tenant-initial",
                    "backend_id": "backend",
                    "model_name": "initial-model"
                }),
            ),
            (
                Collection::Agent,
                json!({
                    "node_did": owner,
                    "tenant_id": "tenant-a",
                    "agent_did": agent,
                    "creation_nonce": binding.creation_nonce,
                    "inference_profile_id": "tenant-initial"
                }),
            ),
        ];
        let plan = DesiredStateApplyPlan::new(
            tenant_docs
                .into_iter()
                .map(|(collection, value)| DesiredStateApplyDocument {
                    collection,
                    add: value.clone(),
                    update: value,
                })
                .collect(),
        )?;
        owner_a_access
            .transact_write("test.tenant_profile_select.seed_tenant", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await?;

        let chosen = select_agent_model_on(
            &owner_a_access,
            &owner,
            agent,
            "backend",
            "next-model",
            None,
            None,
        )
        .await?;
        assert_ne!(
            chosen.profile_id, "node-target-model",
            "tenant model selection must not reuse a node-tier profile"
        );
        home.node_access()
            .transact_readonly("test.tenant_profile_select.verify", |txn| {
                let owner = owner.as_str();
                let profile_id = chosen.profile_id.as_str();
                Box::pin(async move {
                    let (_, raw) = gents_documents::read_desired_state_record_scoped_in_txn(
                        txn,
                        Collection::InferenceProfile,
                        owner,
                        "tenant-a",
                        profile_id,
                    )
                    .await?
                    .expect("new profile created in tenant-a");
                    assert_eq!(raw["tenant_id"], json!("tenant-a"));
                    assert!(
                        gents_documents::read_desired_state_record_scoped_in_txn(
                            txn,
                            Collection::InferenceProfile,
                            owner,
                            gents_store::identity::DEFAULT_TENANT_ID,
                            profile_id,
                        )
                        .await?
                        .is_none(),
                        "no node-tier copy created"
                    );
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;

        home.store.node.shutdown().await?;
        Ok(())
    }
}
