use gents_observe::client_operations::manage::principal::*;
#[cfg(test)]
mod editor;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_test_support::ServedRuntimeHome;
    use anyhow::Result;
    use gents_documents::patch::SelfConfigTarget;
    use gents_documents::{
        apply_desired_state_plan, read_desired_state_record_in_txn, DesiredStateApplyPlan, Node,
    };
    use gents_store::collection::Collection;
    use gents_store::config_client::ConfigAccess;
    use serde_json::json;

    #[nuclei::test]
    async fn node_replacement_keeps_authored_metadata_and_scoped_default_binding() -> Result<()> {
        let runtime = ServedRuntimeHome::start().await;
        let access = runtime.user_access();
        let other = runtime.node_did();
        let default = runtime.provision_agent().await;
        let target = runtime.fresh_did().await;
        let config: gents_documents::NodeExportConfig = serde_json::from_value(json!({
            "node":{"node_did":other},
            "inference_backends":[{"node_did":other,"backend_id":"backend","name":"Backend","provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1","auth":{"kind":"unauthenticated"}}],
            "inference_profiles":[{"node_did":other,"profile_id":"profile","backend_id":"backend","model_name":"model"}],
            "agents":[{"node_did":other,"agent_did":default.agent_did,"creation_nonce":default.creation_nonce,"inference_profile_id":"profile"}]
        }))?;
        let plan = DesiredStateApplyPlan::from_node_export_config(&config)?;
        access
            .transact_write("desktop.node.seed", |txn| {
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
        let target = target.as_str();
        let document: Node = serde_json::from_value(
            json!({"node_did":target,"display_name":"Agent","avatar":"12","created_at":"2026-01-01T00:00:00Z","created_by":"did:test:creator","tags":["team"]}),
        )?;
        upsert_node_on(&access, &document).await?;
        access
            .transact_readonly("desktop.node.verify", |txn| {
                Box::pin(async move {
                    let (_, value) =
                        read_desired_state_record_in_txn(txn, Collection::Node, target, target)
                            .await?
                            .unwrap();
                    let saved: Node = serde_json::from_value(value)?;
                    assert_eq!(saved.created_at.as_deref(), Some("2026-01-01T00:00:00Z"));
                    assert_eq!(saved.created_by.as_deref(), Some("did:test:creator"));
                    assert_eq!(saved.tags, vec!["team"]);
                    assert_eq!(saved.avatar.as_deref(), Some("12"));
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        runtime.shutdown().await;
        Ok(())
    }
    #[nuclei::test]
    async fn setting_the_default_enables_it_and_recovers_a_stored_disabled_default() -> Result<()> {
        let runtime = ServedRuntimeHome::start().await;
        let access = runtime.user_access();
        let owner = runtime.node_did();
        let first = runtime.provision_agent().await;
        let second = runtime.provision_agent().await;
        let seed: gents_documents::NodeExportConfig = serde_json::from_value(json!({
            "node":{"node_did":owner,"avatar":"12","tags":["keep"]},
            "default_agent_selection":{"node_did":owner,"default_agent_did":first.agent_did},
            "inference_backends":[{"node_did":owner,"backend_id":"backend","name":"Backend","provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1","auth":{"kind":"unauthenticated"}}],
            "inference_profiles":[{"node_did":owner,"profile_id":"profile","backend_id":"backend","model_name":"model"}],
            "agents":[
                {"node_did":owner,"agent_did":first.agent_did,"creation_nonce":first.creation_nonce,"inference_profile_id":"profile"},
                {"node_did":owner,"agent_did":second.agent_did,"creation_nonce":second.creation_nonce,"inference_profile_id":"profile","enabled":false}
            ]
        }))?;
        let plan = DesiredStateApplyPlan::from_node_export_config(&seed)?;
        access
            .transact_write("desktop.default.seed", |txn| {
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
        // The native admin disables the default with a raw GraphQL mutation,
        // outside desired-state publication, which would refuse it.
        runtime
            .user_graphql_access()
            .write(
                "test.default.stale",
                &format!(
                    r#"mutation {{ update_Agent(
                        filter: {{ node_did: {{ _eq: "{}" }}, agent_did: {{ _eq: "{}" }} }},
                        input: {{ enabled: false }}
                    ) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(owner),
                    gents_store::graphql::escape_graphql_string(&first.agent_did),
                ),
            )
            .await?;

        assert!(set_default_agent_on(&access, owner, "missing")
            .await
            .is_err());
        set_default_agent_on(&access, owner, &second.agent_did).await?;
        let second_did = second.agent_did.as_str();
        access
            .transact_readonly("desktop.default.verify", |txn| {
                Box::pin(async move {
                    let (_, selection) = read_desired_state_record_in_txn(
                        txn,
                        Collection::DefaultAgentSelection,
                        owner,
                        owner,
                    )
                    .await?
                    .unwrap();
                    assert_eq!(selection["default_agent_did"], second_did);
                    let (_, node) =
                        read_desired_state_record_in_txn(txn, Collection::Node, owner, owner)
                            .await?
                            .unwrap();
                    assert_eq!(node["tags"], json!(["keep"]));
                    assert_eq!(node["avatar"], "12");
                    let (_, second) =
                        read_desired_state_record_in_txn(txn, Collection::Agent, owner, second_did)
                            .await?
                            .unwrap();
                    assert_eq!(second["enabled"], true);
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        runtime.shutdown().await;
        Ok(())
    }

    #[nuclei::test]
    async fn component_apply_is_partial_atomic_scoped_and_preserves_node() -> Result<()> {
        let runtime = ServedRuntimeHome::start_unpublished().await;
        let access = runtime.user_access();
        let owner = runtime.node_did();
        runtime
            .publish_node(json!({"display_name":"Keep name","avatar":"12","created_at":"2026-01-01T00:00:00Z","created_by":"did:test:creator","tags":["keep"]}))
            .await;
        let agent = runtime.provision_agent().await;
        let missing = runtime.fresh_did().await;
        let missing = missing.as_str();
        let seed: gents_documents::NodeExportConfig = serde_json::from_value(json!({
            "node":{"node_did":owner,"display_name":"Keep name","avatar":"12","created_at":"2026-01-01T00:00:00Z","created_by":"did:test:creator","tags":["keep"]},
            "default_agent_selection":{"node_did":owner,"default_agent_did":agent.agent_did},
            "inference_backends":[{"node_did":owner,"backend_id":"backend","name":"Backend","provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1","auth":{"kind":"unauthenticated"}}],
            "inference_profiles":[{"node_did":owner,"profile_id":"profile","backend_id":"backend","model_name":"model"}],
            "agents":[{"node_did":owner,"agent_did":agent.agent_did,"creation_nonce":agent.creation_nonce,"context_id":"context","inference_profile_id":"profile"}],
            "contexts":[{"node_did":owner,"context_id":"context","system_prompt":"initial"}]
        }))?;
        let plan = DesiredStateApplyPlan::from_node_export_config(&seed)?;
        access
            .transact_write("desktop.component.seed", |txn| {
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
        let input = json!({"node":{"node_did":owner},"contexts":[{"node_did":owner,"context_id":"context","system_prompt":"literal ${NOT_AN_ENV} {{ not_a_template }}"}]});
        let document = serde_json::from_value(input.clone())?;
        apply_config_components(&access, &document).await?;
        let mut invalid = input.clone();
        invalid["contexts"][0]["system_prompt"] = json!("must roll back");
        invalid["inference_profiles"] = json!([{"node_did":owner,"profile_id":"bad","backend_id":"missing","model_name":"model"}]);
        assert!(
            apply_config_components(&access, &serde_json::from_value(invalid)?)
                .await
                .is_err()
        );
        let mut foreign = input.clone();
        foreign["contexts"][0]["node_did"] = json!("did:test:foreign");
        assert!(
            apply_config_components(&access, &serde_json::from_value(foreign)?)
                .await
                .is_err()
        );
        for (key, value) in [
            ("display_name", json!("discarded")),
            ("created_at", json!("2026-02-01T00:00:00Z")),
            ("created_by", json!("other")),
            ("enabled", json!(false)),
            ("tags", json!(["other"])),
        ] {
            let mut changed = input.clone();
            changed["node"][key] = value;
            assert!(
                apply_config_components(&access, &serde_json::from_value(changed)?)
                    .await
                    .is_err(),
                "must reject meaningful node setting {key}"
            );
        }
        let absent = serde_json::from_value(json!({"node":{"node_did":missing}}))?;
        assert!(apply_config_components(&access, &absent).await.is_err());
        let agent_did = agent.agent_did.as_str();
        access
            .transact_readonly("desktop.component.verify", |txn| {
                Box::pin(async move {
                    let (_, node) =
                        read_desired_state_record_in_txn(txn, Collection::Node, owner, owner)
                            .await?
                            .unwrap();
                    assert_eq!(node["display_name"], "Keep name");
                    let (_, selection) = read_desired_state_record_in_txn(
                        txn,
                        Collection::DefaultAgentSelection,
                        owner,
                        owner,
                    )
                    .await?
                    .unwrap();
                    assert_eq!(selection["default_agent_did"], agent_did);
                    assert_eq!(node["created_by"], "did:test:creator");
                    assert_eq!(node["tags"], json!(["keep"]));
                    assert_eq!(node["avatar"], "12");
                    assert!(read_desired_state_record_in_txn(
                        txn,
                        Collection::InferenceProfile,
                        owner,
                        "profile"
                    )
                    .await?
                    .is_some());
                    assert!(read_desired_state_record_in_txn(
                        txn,
                        Collection::InferenceProfile,
                        owner,
                        "bad"
                    )
                    .await?
                    .is_none());
                    assert!(read_desired_state_record_in_txn(
                        txn,
                        Collection::Node,
                        missing,
                        missing
                    )
                    .await?
                    .is_none());
                    let (_, context) = read_desired_state_record_in_txn(
                        txn,
                        Collection::AgentContext,
                        owner,
                        "context",
                    )
                    .await?
                    .unwrap();
                    assert_eq!(
                        context["system_prompt"],
                        "literal ${NOT_AN_ENV} {{ not_a_template }}"
                    );
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        runtime.shutdown().await;
        Ok(())
    }

    #[nuclei::test]
    async fn operator_patch_sets_agent_request_workers_with_a_context_edit() -> Result<()> {
        let runtime = ServedRuntimeHome::start_unpublished().await;
        let access = runtime.user_access();
        let owner = runtime.node_did();
        runtime.publish_node(json!({})).await;
        let agent = runtime.provision_agent().await;
        let seed: gents_documents::NodeExportConfig = serde_json::from_value(json!({
            "node":{"node_did":owner},
            "inference_backends":[{"node_did":owner,"backend_id":"backend","name":"Backend","provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1","auth":{"kind":"unauthenticated"}}],
            "inference_profiles":[{"node_did":owner,"profile_id":"profile","backend_id":"backend","model_name":"model"}],
            "agents":[{"node_did":owner,"agent_did":agent.agent_did,"creation_nonce":agent.creation_nonce,"context_id":"context","inference_profile_id":"profile"}],
            "contexts":[{"node_did":owner,"context_id":"context","system_prompt":"initial"}]
        }))?;
        apply_config_components(&access, &seed).await?;
        let patches = |workers: Option<serde_json::Value>| {
            vec![
                (
                    SelfConfigTarget::AgentContext,
                    "context".to_owned(),
                    vec![("system_prompt".to_owned(), Some(json!("edited")))],
                ),
                (
                    SelfConfigTarget::Agent,
                    agent.agent_did.clone(),
                    vec![("request_workers".to_owned(), workers)],
                ),
            ]
        };
        let stored = |access: &ConfigAccess| {
            let did = agent.agent_did.clone();
            let access = access.clone();
            async move {
                access
                    .transact_readonly("test.agent.workers", |txn| {
                        let did = did.clone();
                        Box::pin(async move {
                            let (_, document) = read_desired_state_record_in_txn(
                                txn,
                                Collection::Agent,
                                owner,
                                &did,
                            )
                            .await?
                            .unwrap();
                            Ok::<_, anyhow::Error>(document["request_workers"].clone())
                        })
                    })
                    .await
            }
        };
        patch_config_components_on(&access, owner, &patches(Some(json!(8)))).await?;
        assert_eq!(stored(&access).await?, json!(8));
        patch_config_components_on(&access, owner, &patches(None)).await?;
        assert!(stored(&access).await?.is_null());
        assert!(
            patch_config_components_on(&access, owner, &patches(Some(json!(0))))
                .await
                .is_err()
        );
        runtime.shutdown().await;
        Ok(())
    }

    #[nuclei::test]
    async fn agent_and_context_save_matches_lean_atomic_publication() -> Result<()> {
        use gents_lean_vocab::families::apply_reconcile_contract_cases_atomic_agent_context as family;
        let cases = family::cases();
        assert!(!cases.is_empty());
        for case in cases {
            let runtime = ServedRuntimeHome::start().await;
            let access = runtime.user_access();
            let owner = runtime.node_did();
            let binding = runtime.provision_agent().await;
            let seed: gents_documents::NodeExportConfig = serde_json::from_value(json!({
                "node":{"node_did":owner},
                "inference_backends":[{"node_did":owner,"backend_id":"backend","name":"Backend","provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1","auth":{"kind":"unauthenticated"}}],
                "inference_profiles":[{"node_did":owner,"profile_id":"profile","backend_id":"backend","model_name":"model"}],
                "tools":[{"node_did":owner,"tools_id":"tools"}],
                "contexts":[{"node_did":owner,"context_id":"context","system_prompt":"initial","tools_id":"tools","description":"retained"}]
            }))?;
            apply_config_components(&access, &seed).await?;
            let agent: gents_documents::Agent = serde_json::from_value(json!({
                "node_did":owner,"agent_did":binding.agent_did,"creation_nonce":binding.creation_nonce,
                "display_name":"Saved","context_id":"context",
                "inference_profile_id":if case.input.agent_valid { "profile" } else { "missing-profile" }
            }))?;
            let patch = gents_protocol::operations::agent::AgentContextPatch {
                context_id: "context".into(),
                changes: serde_json::from_value(
                    json!({"system_prompt":"edited","tools_id":if case.input.context_valid { "tools" } else { "missing-tools" }}),
                )?,
            };
            let admission = gents_session::operations::agent::observe(
                &access,
                owner,
                std::slice::from_ref(&binding.agent_did),
                None,
            )
            .await?;
            let outcome = access
                .transact_write("test.agent_context.atomic", |txn| {
                    let (agent, binding, admission, patch) = (&agent, &binding, &admission, &patch);
                    Box::pin(async move {
                        gents_session::operations::agent::put_in_txn(
                            txn,
                            owner,
                            admission,
                            agent,
                            Some(binding.clone()),
                            Some(patch),
                            &gents_session::surface_root::SelfConfigProcessCeiling::default(),
                        )
                        .await
                        .map_err(anyhow::Error::new)
                    })
                })
                .await;
            let accepted = outcome.is_ok();
            case.check(accepted);
            access
                .transact_readonly("test.agent_context.verify", |txn| {
                    let binding = &binding;
                    Box::pin(async move {
                        let (_, context) = read_desired_state_record_in_txn(
                            txn,
                            Collection::AgentContext,
                            owner,
                            "context",
                        )
                        .await?
                        .unwrap();
                        let agent = read_desired_state_record_in_txn(
                            txn,
                            Collection::Agent,
                            owner,
                            &binding.agent_did,
                        )
                        .await?;
                        assert_eq!(agent.is_some(), accepted);
                        assert_eq!(
                            context["system_prompt"],
                            if accepted { "edited" } else { "initial" }
                        );
                        assert_eq!(context["description"], "retained");
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await?;
            runtime.shutdown().await;
        }
        Ok(())
    }

    #[nuclei::test]
    async fn component_patch_preserves_hidden_auth_and_rolls_back_invalid_companion() -> Result<()>
    {
        use gents_documents::patch::SelfConfigTarget;
        let runtime = ServedRuntimeHome::start().await;
        let access = runtime.user_access();
        let owner = runtime.node_did();
        let other_patch = runtime.fresh_did().await;
        let other_patch = other_patch.as_str();
        let absent = runtime.fresh_did().await;
        for scope in [owner, other_patch] {
            let config: gents_documents::NodeExportConfig = serde_json::from_value(json!({
                "node":{"node_did":scope},
                "inference_backends":[{"node_did":scope,"backend_id":" backend ","name":"Backend","provider_kind":"OpenAiCompatible","endpoint":"http://localhost:8000/v1","auth":{"kind":"api_key","key":"secret-retained"},"connect_timeout_secs":7,"discovery_timeout_secs":8,"max_queue_depth":0,"tags":["retained"]}],
                "inference_profiles":[{"node_did":scope,"profile_id":"profile","backend_id":" backend ","model_name":"initial"}]
            }))?;
            let plan = DesiredStateApplyPlan::from_node_export_config(&config)?;
            access
                .transact_write("test.patch.seed", |txn| {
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
        }
        let mut seeded = Vec::new();
        for scope in [owner, other_patch] {
            let backend: Option<(String, serde_json::Value)> = access
                .transact_readonly("test.patch.seeded", |txn| {
                    Box::pin(async move {
                        read_desired_state_record_in_txn(
                            txn,
                            Collection::InferenceBackend,
                            scope,
                            " backend ",
                        )
                        .await
                    })
                })
                .await?;
            seeded.push(backend.unwrap().1["auth"].clone());
        }
        let patch = |target, id: &str, fields: serde_json::Value| {
            (
                target,
                id.to_owned(),
                fields
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), Some(v.clone())))
                    .collect(),
            )
        };
        patch_config_components_on(
            &access,
            owner,
            &[
                patch(
                    SelfConfigTarget::InferenceBackend,
                    " backend ",
                    json!({"name":"Renamed"}),
                ),
                patch(
                    SelfConfigTarget::InferenceProfile,
                    "profile",
                    json!({"model_name":"selected"}),
                ),
            ],
        )
        .await?;
        let read = || {
            access.transact_readonly("test.patch.read", |txn| {
                Box::pin(async move {
                    let (_, backend) = read_desired_state_record_in_txn(
                        txn,
                        Collection::InferenceBackend,
                        owner,
                        " backend ",
                    )
                    .await?
                    .unwrap();
                    let (_, profile) = read_desired_state_record_in_txn(
                        txn,
                        Collection::InferenceProfile,
                        owner,
                        "profile",
                    )
                    .await?
                    .unwrap();
                    Ok::<_, anyhow::Error>((backend, profile))
                })
            })
        };
        let before = read().await?;
        // The runtime moves the seeded API key into a node credential; the
        // patch must retain that hidden reference unchanged.
        assert_eq!(seeded[0]["kind"], "credential");
        assert!(seeded[0].get("key").is_none());
        assert_eq!(before.0["auth"], seeded[0]);
        assert_eq!(before.0["max_queue_depth"], 0);
        assert_eq!(before.0["connect_timeout_secs"], 7);
        assert_eq!(before.0["discovery_timeout_secs"], 8);
        assert_eq!(before.0["tags"], json!(["retained"]));
        assert_eq!(before.1["model_name"], "selected");
        assert!(patch_config_components_on(&access, owner, &[
            patch(SelfConfigTarget::InferenceBackend," backend ",json!({"endpoint":"http://changed:9000/v1","auth":{"kind":"api_key","key":"replace"}})),
            patch(SelfConfigTarget::InferenceProfile,"profile",json!({"model_name":"replacement", "context_window":0})),
        ]).await.is_err());
        assert_eq!(read().await?, before);
        assert!(patch_config_components_on(&access, &absent, &[])
            .await
            .is_err());
        let duplicate = patch(
            SelfConfigTarget::InferenceBackend,
            " backend ",
            json!({"name":"duplicate"}),
        );
        assert!(
            patch_config_components_on(&access, owner, &[duplicate.clone(), duplicate])
                .await
                .is_err()
        );
        patch_config_components_on(
            &access,
            owner,
            &[patch(
                SelfConfigTarget::InferenceBackend,
                " backend ",
                json!({"auth":{"kind":"unauthenticated"},"max_queue_depth":0}),
            )],
        )
        .await?;
        assert_eq!(read().await?.0["auth"], json!({"kind":"unauthenticated"}));
        let other_seeded = &seeded[1];
        access
            .transact_readonly("test.patch.foreign", |txn| {
                Box::pin(async move {
                    let (_, other) = read_desired_state_record_in_txn(
                        txn,
                        Collection::InferenceBackend,
                        other_patch,
                        " backend ",
                    )
                    .await?
                    .unwrap();
                    assert_eq!(other["auth"], *other_seeded);
                    assert_eq!(other["name"], "Backend");
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await?;
        runtime.shutdown().await;
        Ok(())
    }
}
