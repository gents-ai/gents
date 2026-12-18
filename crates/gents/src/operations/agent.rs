use gents_session::operations::agent::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_test_support::ServedRuntimeHome;
    use gents_documents::Agent;
    use serde_json::json;

    #[nuclei::test]
    async fn put_stores_and_changes_request_workers() {
        let runtime = ServedRuntimeHome::start().await;
        let access = runtime.user_access();
        let owner = runtime.node_did();
        let binding = runtime.provision_agent().await;
        let seed: gents_documents::NodeExportConfig = serde_json::from_value(json!({
            "node":{"node_did":owner},
            "inference_backends":[{"node_did":owner,"backend_id":"backend","name":"Backend","provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1","auth":{"kind":"unauthenticated"}}],
            "inference_profiles":[{"node_did":owner,"profile_id":"profile","backend_id":"backend","model_name":"model"}],
            "tools":[{"node_did":owner,"tools_id":"tools"}],
            "contexts":[{"node_did":owner,"context_id":"context","system_prompt":"initial","tools_id":"tools"}]
        }))
        .unwrap();
        gents_observe::client_operations::apply_config_components_on(&access, &seed)
            .await
            .unwrap();
        let mut agent: Agent = serde_json::from_value(json!({
            "node_did":owner,"agent_did":binding.agent_did,"creation_nonce":binding.creation_nonce,
            "display_name":"Saved","context_id":"context","inference_profile_id":"profile",
            "request_workers":24
        }))
        .unwrap();
        let stored = |node: std::sync::Arc<defra_node::Node>| {
            let (owner, did) = (owner.to_owned(), binding.agent_did.clone());
            async move {
                gents_documents::load_agent(&node, &owner, &did)
                    .await
                    .unwrap()
                    .unwrap()
                    .request_workers
            }
        };

        put(
            &access,
            owner,
            &agent,
            Some(binding.clone()),
            false,
            &Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(stored(runtime.node().clone()).await, Some(24));

        agent.request_workers = Some(40);
        put(&access, owner, &agent, None, false, &Default::default())
            .await
            .unwrap();
        assert_eq!(stored(runtime.node().clone()).await, Some(40));

        agent.request_workers = None;
        put(&access, owner, &agent, None, false, &Default::default())
            .await
            .unwrap();
        assert_eq!(stored(runtime.node().clone()).await, None);
    }
}
