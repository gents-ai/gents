use gents_observe::client_operations::manage::behavior::*;
#[cfg(test)]
mod client_signed_tests;
#[cfg(test)]
use anyhow::Result;
#[cfg(test)]
use gents_documents::{
    apply_desired_state_plan, read_desired_state_record_in_txn, DesiredStateApplyDocument,
    DesiredStateApplyPlan,
};
#[cfg(test)]
use gents_store::collection::Collection;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_test_support::ServedRuntimeHome;
    use gents_documents::patch::SelfConfigTarget;
    use gents_protocol::operations::document::DocumentDeleteError;
    use gents_session::operations::document::delete;
    use serde_json::json;

    #[nuclei::test]
    async fn context_delete_removes_the_scoped_document() -> Result<()> {
        let runtime = ServedRuntimeHome::start().await;
        let owner = runtime.node_did();
        let access = runtime.user_access();
        let context = json!({
            "node_did": owner,
            "context_id": "temporary",
            "display_name": "Temporary"
        });
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: Collection::AgentContext,
            add: context.clone(),
            update: context,
        }])?;
        access
            .transact_write("test.context.create", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;

        delete(&access, owner, SelfConfigTarget::AgentContext, "temporary").await?;
        assert!(matches!(
            delete(&access, owner, SelfConfigTarget::AgentContext, "temporary").await,
            Err(DocumentDeleteError::TargetMissing { .. })
        ));
        runtime.shutdown().await;
        Ok(())
    }

    /// The runtime's own Node is `alpha`; `beta` is a second Node scope the
    /// User publishes on the same store, holding same-named backend and
    /// profile documents, so every delete is checked against its own scope.
    #[nuclei::test]
    async fn agent_and_profile_deletion_obey_canonical_owned_references() -> Result<()> {
        let runtime = ServedRuntimeHome::start().await;
        let access = runtime.user_access();
        let alpha = runtime.node_did().to_owned();
        let beta = runtime.publish_foreign_node().await;
        let review_alpha = runtime.provision_agent().await;
        let review_beta = runtime.provision_agent().await;
        for (owner, review) in [(&alpha, &review_alpha), (&beta, &review_beta)] {
            let backend = serde_json::from_value(json!({
                "node_did":owner, "backend_id":"backend", "name":"Backend",
                "provider_kind":"OpenAiCompatible", "endpoint":"http://localhost:8000/v1", "auth":{"kind":"unauthenticated"}
            }))?;
            gents_documents::write_inference_backend_document(
                &access,
                &backend,
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await?;
            let profile = serde_json::from_value(json!({
                "node_did":owner,"profile_id":"profile","backend_id":"backend","model_name":"model","reasoning_effort":"high"
            }))?;
            gents_observe::client_operations::manage::profile::upsert_inference_profile_on(
                &access, &profile,
            )
            .await?;
            let agent = serde_json::from_value(json!({
                "node_did":owner,"agent_did":review.agent_did,"creation_nonce":review.creation_nonce,
                "inference_profile_id":"profile"
            }))?;
            upsert_agent_on(&access, &agent).await?;
        }
        let review = review_alpha.agent_did.as_str();
        let invalid = serde_json::from_value(json!({
            "node_did":alpha,"agent_did":review,"creation_nonce":review_alpha.creation_nonce,
            "inference_profile_id":"profile","context_id":"missing"
        }))?;
        assert!(upsert_agent_on(&access, &invalid).await.is_err());
        assert!(matches!(
            delete(
                &access,
                &alpha,
                SelfConfigTarget::InferenceProfile,
                "profile"
            )
            .await,
            Err(DocumentDeleteError::StillReferenced { .. })
        ));
        let target = json!({
            "node_did":alpha,"target_id":"target","target_node_did":alpha,"agent_did":review,"name":"reviewer"
        });
        let target_plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: Collection::AgentTarget,
            add: target.clone(),
            update: target,
        }])?;
        access
            .transact_write("test.target", |txn| {
                let plan = &target_plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        assert!(matches!(
            delete(&access, &alpha, SelfConfigTarget::Agent, review).await,
            Err(DocumentDeleteError::StillReferenced { .. })
        ));
        delete(
            &access,
            &beta,
            SelfConfigTarget::Agent,
            &review_beta.agent_did,
        )
        .await?;
        delete(
            &access,
            &beta,
            SelfConfigTarget::InferenceProfile,
            "profile",
        )
        .await?;
        assert!(matches!(
            delete(&access, &alpha, SelfConfigTarget::Agent, review).await,
            Err(DocumentDeleteError::StillReferenced { .. })
        ));
        let remove_target = DesiredStateApplyPlan::new(Vec::new())?.with_removals(vec![(
            Collection::AgentTarget,
            alpha.clone(),
            "target".into(),
        )])?;
        access
            .transact_write("test.target.remove", |txn| {
                let plan = &remove_target;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        let fallback_profile = serde_json::from_value(json!({
            "node_did":alpha,"profile_id":"fallback","backend_id":"backend","model_name":"model"
        }))?;
        gents_observe::client_operations::manage::profile::upsert_inference_profile_on(
            &access,
            &fallback_profile,
        )
        .await?;
        let fallback = runtime.provision_agent().await;
        let fallback_agent = serde_json::from_value(json!({
            "node_did":alpha,"agent_did":fallback.agent_did,"creation_nonce":fallback.creation_nonce,
            "inference_profile_id":"fallback"
        }))?;
        upsert_agent_on(&access, &fallback_agent).await?;
        for default in [review, fallback.agent_did.as_str()] {
            let alpha = alpha.as_str();
            access
                .transact_write("test.node.default", |txn| {
                    Box::pin(async move {
                        let value = match read_desired_state_record_in_txn(
                            txn,
                            Collection::DefaultAgentSelection,
                            alpha,
                            alpha,
                        )
                        .await?
                        {
                            Some((_, mut value)) => {
                                value["default_agent_did"] = json!(default);
                                value
                            }
                            None => serde_json::to_value(
                                gents_documents::DefaultAgentSelection::new(alpha, default),
                            )?,
                        };
                        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
                            collection: Collection::DefaultAgentSelection,
                            add: value.clone(),
                            update: value,
                        }])?;
                        apply_desired_state_plan(
                            txn,
                            &plan,
                            &gents_inference::resolved::ProviderProfilePolicy,
                        )
                        .await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await?;
            if default == review {
                assert!(matches!(
                    delete(&access, alpha, SelfConfigTarget::Agent, review).await,
                    Err(DocumentDeleteError::StillReferenced { .. })
                ));
                let disable = gents_observe::client_operations::manage::principal::patch_config_components_on(
                    &access,
                    alpha,
                    &[(
                        gents_documents::patch::SelfConfigTarget::Agent,
                        review.into(),
                        vec![("enabled".into(), Some(json!(false)))],
                    )],
                )
                .await
                .unwrap_err();
                assert!(
                    format!("{disable:#}").contains("must stay enabled"),
                    "{disable:#}"
                );
            }
        }
        delete(&access, &alpha, SelfConfigTarget::Agent, review).await?;
        delete(
            &access,
            &alpha,
            SelfConfigTarget::InferenceProfile,
            "profile",
        )
        .await?;
        runtime.shutdown().await;
        Ok(())
    }
}
