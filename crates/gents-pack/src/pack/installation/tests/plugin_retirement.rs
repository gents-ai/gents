use std::collections::{BTreeMap, BTreeSet};

use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use serde_json::json;

use super::*;
use crate::pack::archive::PackArchive;
use crate::pack::node_packs::{Distribution, NodePacks};
use crate::pack::{
    decide_plugin_retirement, decide_plugin_update_retirement, observe_home_node, PackRemovalError,
    PackSource, PluginRetirementDecision, PluginRetirementObservation,
};

fn build_multi_plugin_pack(
    namespace: &str,
    pack_name: &str,
    version: &str,
    kind: &str,
    plugins: &[(&str, &[u8])],
    config: Option<Value>,
) -> (tempfile::TempDir, PackArchive) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("pack");
    std::fs::create_dir_all(root.join("plugins")).unwrap();
    let mut assets = vec!["README.md".to_owned()];
    let mut manifest_plugins = Vec::new();
    for (name, output) in plugins {
        let wat = crate::plugin::test_fixtures::constant_output_wat(output);
        let afb = crate::plugin::test_fixtures::build_plugin_afb(&wat);
        let artifact = format!("plugins/{name}.afb");
        std::fs::write(root.join(&artifact), afb).unwrap();
        assets.push(artifact.clone());
        manifest_plugins.push(json!({
            "name": name,
            "description": format!("Test plugin {name}"),
            "artifact": artifact,
            "language": "rust",
            "input_schema": {"type": "object", "properties": {}, "additionalProperties": false},
        }));
    }
    if let Some(config) = &config {
        assets.push("pack_config.json".to_owned());
        std::fs::write(
            root.join("pack_config.json"),
            serde_json::to_vec_pretty(config).unwrap(),
        )
        .unwrap();
    }
    let mut manifest = json!({
        "manifest_version": 1,
        "name": pack_name,
        "namespace": namespace,
        "version": version,
        "description": "Multi-plugin retirement test fixture",
        "authors": [namespace],
        "tags": [],
        "kind": kind,
        "assets": assets,
        "plugins": manifest_plugins,
    });
    if config.is_some() {
        manifest["config"] = json!("pack_config.json");
    }
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "# test pack\n").unwrap();
    let (bytes, _) = crate::pack::archive::pack_dir(&root).unwrap();
    let archive = PackArchive::from_bytes(&bytes).unwrap();
    (dir, archive)
}

/// Real ACP-enforced embedded node (`SignedHome`) with a User (owner), a
/// runtime identity (`runtime_reader`), an acting agent (`actor_access`) that
/// can read `visible-tools`, and a sibling agent whose `hidden-tools`
/// `actor_access` cannot read (only User and `runtime_reader` can).
struct AcpRetirementFixture {
    _db: gents_store::test_support::TestStore,
    owner: String,
    node_binding: gents_documents::ConfigurationNodeBinding,
    user_access: ConfigAccess,
    actor_access: ConfigAccess,
    visible_agent: String,
    hidden_agent: String,
}

impl AcpRetirementFixture {
    async fn setup(visible_plugins: &[String], hidden_plugins: &[String]) -> Self {
        let (db, _user, user_access) = gents_documents::test_support::SignedHome::start(
            "plugin-retirement",
            Default::default(),
        )
        .await
        .into_parts();
        let runtime = db.node_identity.clone();
        let owner = runtime.did().to_owned();
        let runtime_did = identity::Did::new(runtime.did()).unwrap();
        let node = db.node.clone();
        let admin = ConfigAccess::local_as(node.clone(), runtime_did);

        let visible_binding =
            gents_store::identity::provision_agent_identity(runtime.as_ref()).unwrap();
        let hidden_binding =
            gents_store::identity::provision_agent_identity(runtime.as_ref()).unwrap();
        let actor_did = identity::Did::new(&visible_binding.agent_did).unwrap();
        gents_store::identity::GrantSet::AgentBaseline
            .grant(&admin, &actor_did)
            .await
            .unwrap();
        for permission in [
            gents_store::config_client::NodePermission::DocumentUpdate,
            gents_store::config_client::NodePermission::DocumentDelete,
            gents_store::config_client::NodePermission::DacRelationAdd,
        ] {
            admin
                .grant_node_permission(&actor_did, permission)
                .await
                .unwrap();
        }
        let make_tools = |id: &str, plugins: &[String]| {
            let entries: Vec<Value> = plugins
                .iter()
                .map(|plugin| json!({"plugin": plugin}))
                .collect();
            json!({
                "node_did": owner,
                "tools_id": id,
                "integrations": if entries.is_empty() { Value::Null } else { json!({"plugins": entries}) },
            })
        };
        let backend = json!({
            "node_did": owner,
            "backend_id": "backend",
            "name": "Test",
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:1/v1",
            "auth": {"kind": "unauthenticated"},
        });
        let profile = json!({
            "node_did": owner,
            "profile_id": "profile",
            "backend_id": "backend",
            "model_name": "test-model",
        });
        let v_tools = make_tools("visible-tools", visible_plugins);
        let h_tools = make_tools("hidden-tools", hidden_plugins);
        let v_ctx =
            json!({"node_did": owner, "context_id": "visible-ctx", "tools_id": "visible-tools"});
        let h_ctx =
            json!({"node_did": owner, "context_id": "hidden-ctx", "tools_id": "hidden-tools"});
        let v_agent = json!({
            "node_did": owner,
            "agent_did": visible_binding.agent_did,
            "creation_nonce": visible_binding.creation_nonce,
            "context_id": "visible-ctx",
            "inference_profile_id": "profile",
            "enabled": true,
        });
        let h_agent = json!({
            "node_did": owner,
            "agent_did": hidden_binding.agent_did,
            "creation_nonce": hidden_binding.creation_nonce,
            "context_id": "hidden-ctx",
            "inference_profile_id": "profile",
            "enabled": true,
        });
        let plan = DesiredStateApplyPlan::new(vec![
            DesiredStateApplyDocument {
                collection: Collection::InferenceBackend,
                add: backend.clone(),
                update: backend,
            },
            DesiredStateApplyDocument {
                collection: Collection::InferenceProfile,
                add: profile.clone(),
                update: profile,
            },
            DesiredStateApplyDocument {
                collection: Collection::Tools,
                add: v_tools.clone(),
                update: v_tools,
            },
            DesiredStateApplyDocument {
                collection: Collection::Tools,
                add: h_tools.clone(),
                update: h_tools,
            },
            DesiredStateApplyDocument {
                collection: Collection::AgentContext,
                add: v_ctx.clone(),
                update: v_ctx,
            },
            DesiredStateApplyDocument {
                collection: Collection::AgentContext,
                add: h_ctx.clone(),
                update: h_ctx,
            },
            DesiredStateApplyDocument {
                collection: Collection::Agent,
                add: v_agent.clone(),
                update: v_agent,
            },
            DesiredStateApplyDocument {
                collection: Collection::Agent,
                add: h_agent.clone(),
                update: h_agent,
            },
        ])
        .unwrap();
        user_access
            .transact_write("test.retirement.seed", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    gents_documents::apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();

        // Grant actor_did read on its own Agent, AgentContext, and Tools, but
        // NOT on hidden-agent / hidden-ctx / hidden-tools.
        let grant_read = |collection: &'static str, filter_field: &'static str, id: String| {
            let user_access = user_access.clone();
            let actor_did = actor_did.clone();
            async move {
                let query = format!(
                    "{{ {collection}(filter: {{{filter_field}: {{_eq: \"{}\"}}}}) {{ _docID }} }}",
                    gents_store::graphql::escape_graphql_string(&id),
                );
                let row = user_access.execute(&query).await.unwrap();
                let doc = row["data"][collection][0]["_docID"].as_str().unwrap();
                user_access
                    .add_actor_relationship(collection, doc, "reader", &actor_did)
                    .await
                    .unwrap();
            }
        };
        let node_doc = user_access
            .execute(&format!(
                "{{ Node(filter: {{node_did: {{_eq: \"{}\"}}}}) {{ _docID }} }}",
                gents_store::graphql::escape_graphql_string(&owner),
            ))
            .await
            .unwrap()["data"]["Node"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        let node_binding = gents_documents::ConfigurationNodeBinding {
            node_did: identity::Did::new(&owner).unwrap(),
            doc_id: node_doc,
            enabled: true,
            default_agent_did: None,
        };
        grant_read("Tools", "tools_id", "visible-tools".into()).await;
        grant_read("AgentContext", "context_id", "visible-ctx".into()).await;
        grant_read("Agent", "agent_did", visible_binding.agent_did.clone()).await;

        let actor_access = ConfigAccess::local_as(node, actor_did);
        assert!(
            actor_access
                .execute(r#"{ Tools(filter: {tools_id: {_eq: "hidden-tools"}}) { _docID } }"#)
                .await
                .unwrap()["data"]["Tools"]
                .as_array()
                .unwrap()
                .is_empty(),
            "hidden-tools must not be readable by the acting agent"
        );
        Self {
            _db: db,
            owner,
            node_binding,
            user_access,
            actor_access,
            visible_agent: visible_binding.agent_did,
            hidden_agent: hidden_binding.agent_did,
        }
    }

    async fn set_tools_plugins(&self, tools_id: &str, plugins: &[&str]) {
        let entries: Vec<Value> = plugins
            .iter()
            .map(|plugin| json!({"plugin": plugin}))
            .collect();
        let integrations = if entries.is_empty() {
            Value::Null
        } else {
            json!({"plugins": entries})
        };
        let tools_doc = self
            .user_access
            .execute(&format!(
                "{{ Tools(filter: {{tools_id: {{_eq: \"{}\"}}}}) {{ _docID }} }}",
                gents_store::graphql::escape_graphql_string(tools_id),
            ))
            .await
            .unwrap()["data"]["Tools"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        self.user_access
            .transact_write("test.retirement.set_tools", |txn| {
                let tools_doc = &tools_doc;
                let integrations = &integrations;
                Box::pin(async move {
                    let mutation = format!(
                        "mutation($input: ToolsMutationInputArg!) {{ update_Tools(docID: \"{}\", input: $input) {{ _docID }} }}",
                        gents_store::graphql::escape_graphql_string(tools_doc)
                    );
                    txn.execute_client_signed_update(
                        &mutation,
                        &json!({"input": {"integrations": integrations}}),
                        gents_protocol::schemas::TOOLS,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
    }

    async fn shutdown(self) {
        self._db.node.shutdown().await.expect("node shutdown");
    }
}

fn classify_retirement_error(err: &anyhow::Error) -> PluginRetirementDecision {
    if gents_protocol::error_chain::find_map_source(err.as_ref(), |cause| {
        matches!(
            cause.downcast_ref::<PackRemovalError>(),
            Some(PackRemovalError::NodeUnobserved)
        )
        .then_some(())
    })
    .is_some()
    {
        return PluginRetirementDecision::RefuseUnobserved;
    }
    if gents_protocol::error_chain::find_map_source(err.as_ref(), |cause| {
        matches!(
            cause.downcast_ref::<PackRemovalError>(),
            Some(PackRemovalError::HiddenPluginSelections { .. })
        )
        .then_some(())
    })
    .is_some()
    {
        return PluginRetirementDecision::RefuseHidden;
    }
    PluginRetirementDecision::RefuseVisible
}

#[tokio::test]
async fn plugin_retirement_decision_conforms_to_lean() {
    let cases = tokio::task::spawn_blocking(|| {
        gents_lean_vocab::families::contracts_pack_installation_plugin_retirement::cases()
    })
    .await
    .unwrap();
    for case in cases {
        let observation = PluginRetirementObservation::parse(&case.input.observation);
        let pure = decide_plugin_retirement(
            observation,
            &case.input.visible_references,
            &case.input.hidden_references,
            &case.input.removed,
        );
        let removed: BTreeSet<String> = case.input.removed.iter().cloned().collect();
        let observed_decision = match observation {
            PluginRetirementObservation::NoNode => {
                let home = tempfile::tempdir().unwrap();
                let observed = observe_home_node(home.path());
                assert_eq!(observed, PluginRetirementObservation::NoNode);
                decide_plugin_retirement(observed, &[], &[], &case.input.removed)
            }
            PluginRetirementObservation::Unobserved => {
                let home = tempfile::tempdir().unwrap();
                std::fs::create_dir_all(gents_store::local::home::default_data_dir(home.path()))
                    .unwrap();
                let observed = observe_home_node(home.path());
                assert_eq!(observed, PluginRetirementObservation::Unobserved);
                decide_plugin_retirement(observed, &[], &[], &case.input.removed)
            }
            PluginRetirementObservation::Observed => {
                let fixture = AcpRetirementFixture::setup(
                    &case.input.visible_references,
                    &case.input.hidden_references,
                )
                .await;
                let outcome =
                    ensure_plugins_unreferenced(&fixture.actor_access, &fixture.owner, &removed)
                        .await;
                let decision = match &outcome {
                    Ok(()) => PluginRetirementDecision::Allow,
                    Err(error) => {
                        let text = format!("{error:#}");
                        if classify_retirement_error(error)
                            == PluginRetirementDecision::RefuseHidden
                        {
                            assert!(
                                !text.contains("hidden-tools")
                                    && !text.contains(&fixture.hidden_agent),
                                "hidden refusal must not disclose unreadable Tools or agent: {text}"
                            );
                        }
                        classify_retirement_error(error)
                    }
                };
                fixture.shutdown().await;
                decision
            }
        };
        assert_eq!(observed_decision, pure);
        case.check(observed_decision.as_str().to_owned());
    }
}

#[tokio::test]
async fn plugin_update_retirement_conforms_to_lean() {
    let cases = tokio::task::spawn_blocking(|| {
        gents_lean_vocab::families::contracts_pack_installation_plugin_update_retirement::cases()
    })
    .await
    .unwrap();
    for case in cases {
        let observation = PluginRetirementObservation::parse(&case.input.observation);
        let pure = decide_plugin_update_retirement(
            observation,
            &case.input.visible_references,
            &case.input.hidden_references,
            &case.input.previous_plugins,
            &case.input.next_plugins,
        );
        let dropped: BTreeSet<String> = crate::pack::dropped_plugin_names(
            &case.input.previous_plugins,
            &case.input.next_plugins,
        )
        .into_iter()
        .collect();
        let observed_decision = match observation {
            PluginRetirementObservation::NoNode => {
                let home = tempfile::tempdir().unwrap();
                let observed = observe_home_node(home.path());
                assert_eq!(observed, PluginRetirementObservation::NoNode);
                decide_plugin_update_retirement(
                    observed,
                    &[],
                    &[],
                    &case.input.previous_plugins,
                    &case.input.next_plugins,
                )
            }
            PluginRetirementObservation::Unobserved => {
                let home = tempfile::tempdir().unwrap();
                std::fs::create_dir_all(gents_store::local::home::default_data_dir(home.path()))
                    .unwrap();
                let observed = observe_home_node(home.path());
                assert_eq!(observed, PluginRetirementObservation::Unobserved);
                decide_plugin_update_retirement(
                    observed,
                    &[],
                    &[],
                    &case.input.previous_plugins,
                    &case.input.next_plugins,
                )
            }
            PluginRetirementObservation::Observed => {
                let fixture = AcpRetirementFixture::setup(
                    &case.input.visible_references,
                    &case.input.hidden_references,
                )
                .await;
                let home = tempfile::tempdir().unwrap();
                let writer = crate::plugin::store::StoreWriter::Offline(home.path().to_owned());
                let prev_specs: Vec<(&str, &[u8])> = case
                    .input
                    .previous_plugins
                    .iter()
                    .map(|coord| {
                        let (_, name) = crate::pack::registry::split_pack_coordinate(coord);
                        (name, br#"{"v":"prev"}"# as &[u8])
                    })
                    .collect();
                let next_specs: Vec<(&str, &[u8])> = case
                    .input
                    .next_plugins
                    .iter()
                    .map(|coord| {
                        let (_, name) = crate::pack::registry::split_pack_coordinate(coord);
                        (name, br#"{"v":"next"}"# as &[u8])
                    })
                    .collect();
                let decision = if next_specs.is_empty() {
                    let doc_config = json!({
                        "node": {"node_did": "${GENTS_PACK_NODE_DID}"},
                        "tools": [{"tools_id": "suite-tools", "display_name": "Suite"}],
                    });
                    let (_d1, prev_archive) = build_multi_plugin_pack(
                        "acme",
                        "suite",
                        "1.0.0",
                        "documents",
                        &prev_specs,
                        Some(doc_config.clone()),
                    );
                    let (_d2, next_archive) = build_multi_plugin_pack(
                        "acme",
                        "suite",
                        "2.0.0",
                        "documents",
                        &[],
                        Some(doc_config),
                    );
                    install_doc_pack(&fixture.user_access, &fixture.owner, &writer, &prev_archive)
                        .await
                        .unwrap();
                    match ensure_plugins_unreferenced(
                        &fixture.actor_access,
                        &fixture.owner,
                        &dropped,
                    )
                    .await
                    {
                        Ok(()) => {
                            install_doc_pack(
                                &fixture.user_access,
                                &fixture.owner,
                                &writer,
                                &next_archive,
                            )
                            .await
                            .unwrap();
                            PluginRetirementDecision::Allow
                        }
                        Err(error) => classify_retirement_error(&error),
                    }
                } else {
                    let (_d1, prev_archive) = build_multi_plugin_pack(
                        "acme",
                        "suite",
                        "1.0.0",
                        "plugins",
                        &prev_specs,
                        None,
                    );
                    let (_d2, next_archive) = build_multi_plugin_pack(
                        "acme",
                        "suite",
                        "2.0.0",
                        "plugins",
                        &next_specs,
                        None,
                    );
                    crate::pack::plugin_lifecycle::install(
                        home.path(),
                        &prev_archive,
                        false,
                        crate::pack::plugin_lifecycle::PluginSlotBindings {
                            owner: None,
                            bindings: &BTreeMap::new(),
                        },
                        InstalledVia::Operator,
                        PackSource::Local { file_name: None },
                        |_, _| async { Ok(()) },
                    )
                    .await
                    .unwrap();
                    let packs = NodePacks {
                        access: &fixture.actor_access,
                        node_did: &fixture.owner,
                        registry_url: crate::pack::registry::DEFAULT_REGISTRY_URL,
                        store: Some(&writer),
                        grants_authority: false,
                    };
                    let distribution =
                        Distribution::stored(next_archive, PackSource::Local { file_name: None });
                    let plan = packs
                        .plan_plugins(
                            "update",
                            &gents_protocol::operations::pack::PackChangeInput::of("acme/suite"),
                            &distribution,
                            Some(&fixture.node_binding),
                        )
                        .await
                        .unwrap();
                    if plan.blockers.is_empty() {
                        PluginRetirementDecision::Allow
                    } else if plan
                        .blockers
                        .iter()
                        .any(|blocker| blocker.get("tools").is_some())
                    {
                        PluginRetirementDecision::RefuseVisible
                    } else {
                        PluginRetirementDecision::RefuseHidden
                    }
                };
                fixture.shutdown().await;
                decision
            }
        };
        assert_eq!(observed_decision, pure);
        case.check(observed_decision.as_str().to_owned());
    }
}

#[tokio::test]
async fn plugins_pack_update_retires_dropped_plugins_or_refuses_when_selected() {
    let fixture = AcpRetirementFixture::setup(&["acme/beta".to_owned()], &[]).await;
    let home = tempfile::tempdir().unwrap();
    let writer = crate::plugin::store::StoreWriter::Offline(home.path().to_owned());
    let (_d1, v1) = build_multi_plugin_pack(
        "acme",
        "suite",
        "1.0.0",
        "plugins",
        &[("alpha", br#"{"p":"alpha"}"#), ("beta", br#"{"p":"beta"}"#)],
        None,
    );
    let (_d2, v2) = build_multi_plugin_pack(
        "acme",
        "suite",
        "2.0.0",
        "plugins",
        &[("alpha", br#"{"p":"alpha"}"#)],
        None,
    );
    let (_d3, v3) = build_multi_plugin_pack(
        "acme",
        "suite",
        "3.0.0",
        "plugins",
        &[("gamma", br#"{"p":"gamma"}"#)],
        None,
    );

    // Install v1 through user_access so PackInstallation is recorded on the node.
    let user_packs = NodePacks {
        access: &fixture.user_access,
        node_did: &fixture.owner,
        registry_url: crate::pack::registry::DEFAULT_REGISTRY_URL,
        store: Some(&writer),
        grants_authority: false,
    };
    let installed_v1 = user_packs
        .install_plugins(
            &Distribution::stored(v1, PackSource::Local { file_name: None }),
            &BTreeMap::new(),
            fixture
                .user_access
                .actor_did()
                .and_then(|d| identity::Did::new(d).ok()),
            None,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
    assert_eq!(installed_v1.plugins.len(), 2);
    let beta_digest = installed_v1
        .plugins
        .iter()
        .find(|p| p.name == "beta")
        .unwrap()
        .digest
        .clone();
    let beta_hex = beta_digest.strip_prefix("sha256:").unwrap().to_owned();
    let alpha_digest = installed_v1
        .plugins
        .iter()
        .find(|p| p.name == "alpha")
        .unwrap()
        .digest
        .clone();
    let alpha_hex = alpha_digest.strip_prefix("sha256:").unwrap().to_owned();

    // 1. Visible selection of acme/beta blocks plan_plugins and refuses + rolls back install_plugins.
    let v2_dist = Distribution::stored(v2, PackSource::Local { file_name: None });
    let plan = user_packs
        .plan_plugins(
            "update",
            &gents_protocol::operations::pack::PackChangeInput::of("acme/suite"),
            &v2_dist,
            None,
        )
        .await
        .unwrap();
    assert_eq!(plan.blockers.len(), 1, "{:?}", plan.blockers);
    assert_eq!(plan.blockers[0]["plugin"], "acme/beta");
    assert_eq!(plan.blockers[0]["tools"], "visible-tools");
    assert_eq!(plan.blockers[0]["agent"], fixture.visible_agent);

    let err = user_packs
        .install_plugins(
            &v2_dist,
            &BTreeMap::new(),
            fixture
                .user_access
                .actor_did()
                .and_then(|d| identity::Did::new(d).ok()),
            None,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .err()
        .expect("updating while dropped plugin is selected must refuse");
    assert!(format!("{err:#}").contains("acme/beta"), "{err:#}");
    assert!(
        crate::plugin::store::read_record(home.path(), "acme", "beta").is_ok(),
        "rollback must restore dropped plugin record"
    );
    assert!(
        crate::plugin::store::read_bytes(home.path(), &beta_hex).is_ok(),
        "rollback must keep dropped plugin bytes"
    );
    assert_eq!(
        crate::pack::read_home_install(home.path(), "acme/suite")
            .unwrap()
            .unwrap()
            .version,
        "1.0.0"
    );

    // 2. Move selection to hidden-tools; actor_access cannot read hidden-tools,
    //    yet plan_plugins blocks without disclosing hidden-tools.
    fixture.set_tools_plugins("visible-tools", &[]).await;
    fixture
        .set_tools_plugins("hidden-tools", &["acme/beta"])
        .await;
    let actor_packs = NodePacks {
        access: &fixture.actor_access,
        node_did: &fixture.owner,
        registry_url: crate::pack::registry::DEFAULT_REGISTRY_URL,
        store: Some(&writer),
        grants_authority: false,
    };
    let hidden_plan = actor_packs
        .plan_plugins(
            "update",
            &gents_protocol::operations::pack::PackChangeInput::of("acme/suite"),
            &v2_dist,
            Some(&fixture.node_binding),
        )
        .await
        .unwrap();
    assert_eq!(hidden_plan.blockers.len(), 1, "{:?}", hidden_plan.blockers);
    let hidden_reason = hidden_plan.blockers[0]["reason"].as_str().unwrap();
    assert!(
        hidden_reason.contains("acme/beta") && hidden_reason.contains("1 Tools document"),
        "{hidden_reason}"
    );
    assert!(
        !hidden_reason.contains("hidden-tools") && !hidden_reason.contains(&fixture.hidden_agent),
        "{hidden_reason}"
    );

    // 3. Unwire hidden-tools: v2 installs, retires acme/beta (record + bytes),
    //    keeps acme/alpha, and updates PackInstallation.
    fixture.set_tools_plugins("hidden-tools", &[]).await;
    let ready_plan = user_packs
        .plan_plugins(
            "update",
            &gents_protocol::operations::pack::PackChangeInput::of("acme/suite"),
            &v2_dist,
            None,
        )
        .await
        .unwrap();
    assert!(ready_plan.blockers.is_empty(), "{:?}", ready_plan.blockers);
    let installed_v2 = user_packs
        .install_plugins(
            &v2_dist,
            &BTreeMap::new(),
            fixture
                .user_access
                .actor_did()
                .and_then(|d| identity::Did::new(d).ok()),
            None,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
    assert_eq!(installed_v2.record.version, "2.0.0");
    assert_eq!(installed_v2.plugins.len(), 1);
    assert!(crate::plugin::store::read_record(home.path(), "acme", "alpha").is_ok());
    assert!(
        crate::plugin::store::read_record(home.path(), "acme", "beta").is_err(),
        "dropped plugin record must be removed"
    );
    assert!(
        crate::plugin::store::read_bytes(home.path(), &beta_hex).is_err(),
        "unreferenced bytes of dropped plugin must be released"
    );
    assert!(crate::plugin::store::read_bytes(home.path(), &alpha_hex).is_ok());

    // 4. Update to v3 (replaces alpha with gamma): retires acme/alpha (record + bytes),
    //    installs acme/gamma, and updates PackInstallation on the node.
    let v3_dist = Distribution::stored(v3, PackSource::Local { file_name: None });
    let installed_v3 = user_packs
        .install_plugins(
            &v3_dist,
            &BTreeMap::new(),
            fixture
                .user_access
                .actor_did()
                .and_then(|d| identity::Did::new(d).ok()),
            None,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
    assert_eq!(installed_v3.record.version, "3.0.0");
    assert_eq!(installed_v3.plugins.len(), 1);
    assert_eq!(installed_v3.plugins[0].name, "gamma");
    assert!(crate::plugin::store::read_record(home.path(), "acme", "alpha").is_err());
    assert!(crate::plugin::store::read_bytes(home.path(), &alpha_hex).is_err());
    assert!(crate::plugin::store::read_record(home.path(), "acme", "gamma").is_ok());
    let rows = fixture
        .user_access
        .execute(
            r#"{ PackInstallation(filter: {coordinate: {_eq: "acme/suite"}}) { _docID plugins } }"#,
        )
        .await
        .unwrap();
    let plugins = rows["data"]["PackInstallation"][0]["plugins"]
        .as_array()
        .unwrap();
    assert_eq!(plugins.len(), 1, "{rows}");
    assert_eq!(plugins[0]["name"], "gamma", "{rows}");
    fixture.shutdown().await;
}

async fn install_doc_pack(
    user_access: &ConfigAccess,
    owner: &str,
    writer: &crate::plugin::store::StoreWriter,
    archive: &PackArchive,
) -> anyhow::Result<InstallReport> {
    let prepared = crate::pack::prepare_document_pack_archive(
        &crate::pack::InstallTarget {
            access: user_access,
            owner,
            plugin_home: Some(writer),
        },
        archive,
        &crate::pack::PackGraphInputs {
            dependencies: &[],
            requested: &BTreeMap::new(),
            environment: &|_| None,
            overrides: &Default::default(),
        },
        InstalledVia::Operator,
    )
    .await?;
    crate::pack::install_prepared_document_pack(
        &crate::pack::InstallTarget {
            access: user_access,
            owner,
            plugin_home: Some(writer),
        },
        archive,
        &[],
        &prepared,
        false,
        InstalledVia::Operator,
        crate::pack::DocumentGraphPolicy {
            drift: DriftPolicy::Refuse,
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
    )
    .await
}

#[tokio::test]
async fn documents_pack_update_retires_dropped_plugins_or_refuses_when_selected() {
    let fixture = AcpRetirementFixture::setup(&["acme/beta".to_owned()], &[]).await;
    let home = tempfile::tempdir().unwrap();
    let writer = crate::plugin::store::StoreWriter::Offline(home.path().to_owned());
    let config = json!({
        "node": {"node_did": "${GENTS_PACK_NODE_DID}"},
        "tools": [{"tools_id": "pack-tools", "display_name": "Pack tools"}],
    });
    let (_d1, v1) = build_multi_plugin_pack(
        "acme",
        "doc_suite",
        "1.0.0",
        "documents",
        &[("alpha", br#"{"d":"alpha"}"#), ("beta", br#"{"d":"beta"}"#)],
        Some(config.clone()),
    );
    let (_d2, v2) = build_multi_plugin_pack(
        "acme",
        "doc_suite",
        "2.0.0",
        "documents",
        &[("alpha", br#"{"d":"alpha"}"#)],
        Some(config.clone()),
    );
    let (_d3, v3) =
        build_multi_plugin_pack("acme", "doc_suite", "3.0.0", "documents", &[], Some(config));

    install_doc_pack(&fixture.user_access, &fixture.owner, &writer, &v1)
        .await
        .unwrap();
    let beta_hex = crate::plugin::store::read_record(home.path(), "acme", "beta")
        .unwrap()
        .digest
        .strip_prefix("sha256:")
        .unwrap()
        .to_owned();
    let alpha_hex = crate::plugin::store::read_record(home.path(), "acme", "alpha")
        .unwrap()
        .digest
        .strip_prefix("sha256:")
        .unwrap()
        .to_owned();

    // Updating to v2 while visible-tools still selects acme/beta refuses and rolls back.
    let err = install_doc_pack(&fixture.user_access, &fixture.owner, &writer, &v2)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("acme/beta"), "{err:#}");
    assert!(crate::plugin::store::read_record(home.path(), "acme", "beta").is_ok());
    assert!(crate::plugin::store::read_bytes(home.path(), &beta_hex).is_ok());

    // Unwire acme/beta: v2 commits and retires acme/beta (record + bytes).
    fixture.set_tools_plugins("visible-tools", &[]).await;
    install_doc_pack(&fixture.user_access, &fixture.owner, &writer, &v2)
        .await
        .unwrap();
    assert!(crate::plugin::store::read_record(home.path(), "acme", "alpha").is_ok());
    assert!(crate::plugin::store::read_record(home.path(), "acme", "beta").is_err());
    assert!(crate::plugin::store::read_bytes(home.path(), &beta_hex).is_err());

    // Updating to v3 (0 plugins) retires acme/alpha (record + bytes).
    install_doc_pack(&fixture.user_access, &fixture.owner, &writer, &v3)
        .await
        .unwrap();
    assert!(crate::plugin::store::read_record(home.path(), "acme", "alpha").is_err());
    assert!(crate::plugin::store::read_bytes(home.path(), &alpha_hex).is_err());
    fixture.shutdown().await;
}

#[tokio::test]
async fn unreadable_agent_with_readable_tools_refuses_without_disclosing_hidden_ids() {
    let fixture = AcpRetirementFixture::setup(&[], &["acme/shared_plug".into()]).await;

    // Grant the acting agent reader on `hidden-tools` ONLY (not `hidden_agent`
    // or `hidden-ctx`), reproducing the case where a readable Tools document is
    // referenced only by an unreadable sibling Agent.
    let hidden_tools_doc = fixture
        .user_access
        .execute(r#"{ Tools(filter: {tools_id: {_eq: "hidden-tools"}}) { _docID } }"#)
        .await
        .unwrap()["data"]["Tools"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let actor_did = identity::Did::new(&fixture.visible_agent).unwrap();
    fixture
        .user_access
        .transact_write("test.retirement.grant_shared_tools", |txn| {
            let doc_id = &hidden_tools_doc;
            let actor_did = &actor_did;
            Box::pin(async move {
                txn.add_actor_relationship("Tools", doc_id, "reader", actor_did)
                    .await
            })
        })
        .await
        .unwrap();

    let removed = BTreeSet::from(["acme/shared_plug".to_owned()]);
    let error = ensure_plugins_unreferenced(&fixture.actor_access, &fixture.owner, &removed)
        .await
        .unwrap_err();
    let counts =
        gents_protocol::error_chain::find_map_source(error.as_ref(), |cause| match cause
            .downcast_ref::<PackRemovalError>(
        ) {
            Some(PackRemovalError::HiddenPluginSelections { counts }) => Some(counts.clone()),
            _ => None,
        })
        .expect("must refuse with HiddenPluginSelections");
    assert_eq!(counts, BTreeMap::from([("acme/shared_plug".to_owned(), 1)]));
    let text = format!("{error:#}");
    assert!(
        !text.contains(&fixture.hidden_agent) && !text.contains("hidden-tools"),
        "hidden refusal must not disclose unreadable agent or Tools IDs: {text}"
    );

    // Point hidden_agent at a missing context ID and verify the runtime
    // inventory failure maps to non-disclosing NodeUnobserved without leaking
    // hidden_agent or the dangling context ID.
    let hidden_agent_doc = fixture
        .user_access
        .execute(&format!(
            r#"{{ Agent(filter: {{agent_did: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&fixture.hidden_agent)
        ))
        .await
        .unwrap()["data"]["Agent"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    fixture
        .user_access
        .transact_write("test.retirement.dangling_hidden_ctx", |txn| {
            let doc_id = &hidden_agent_doc;
            Box::pin(async move {
                let mutation = format!(
                    "mutation($input: AgentMutationInputArg!) {{ update_Agent(docID: \"{}\", input: $input) {{ _docID }} }}",
                    gents_store::graphql::escape_graphql_string(doc_id)
                );
                txn.execute_client_signed_update(
                    &mutation,
                    &json!({"input": {"context_id": "secret-missing-context"}}),
                    gents_protocol::schemas::AGENT,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();

    let err = ensure_plugins_unreferenced(&fixture.actor_access, &fixture.owner, &removed)
        .await
        .unwrap_err();
    let is_unobserved = gents_protocol::error_chain::find_map_source(err.as_ref(), |cause| {
        matches!(
            cause.downcast_ref::<PackRemovalError>(),
            Some(PackRemovalError::NodeUnobserved)
        )
        .then_some(())
    })
    .is_some();
    assert!(
        is_unobserved,
        "hidden read error must map to NodeUnobserved, got: {err:#}"
    );
    let err_text = format!("{err:#}");
    assert!(
        !err_text.contains(&fixture.hidden_agent) && !err_text.contains("secret-missing-context"),
        "error path must not disclose hidden agent or context IDs: {err_text}"
    );
    fixture.shutdown().await;
}

#[test]
fn observe_home_node_fails_closed_on_partial_state_symlinks_and_missing_home() {
    let clean = tempfile::tempdir().unwrap();
    assert_eq!(
        observe_home_node(clean.path()),
        PluginRetirementObservation::NoNode
    );

    // Regular init.json -> Observed.
    let initialized = tempfile::tempdir().unwrap();
    std::fs::write(
        gents_store::local::home::init_config_path(initialized.path()),
        b"{}",
    )
    .unwrap();
    assert_eq!(
        observe_home_node(initialized.path()),
        PluginRetirementObservation::Observed
    );

    // Missing home directory -> Unobserved.
    assert_eq!(
        observe_home_node(&clean.path().join("does-not-exist")),
        PluginRetirementObservation::Unobserved
    );

    // Partial markers (data/, runtime.json, keys/) -> Unobserved.
    let with_data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(gents_store::local::home::default_data_dir(with_data.path())).unwrap();
    assert_eq!(
        observe_home_node(with_data.path()),
        PluginRetirementObservation::Unobserved
    );

    let with_runtime = tempfile::tempdir().unwrap();
    std::fs::write(
        with_runtime
            .path()
            .join(gents_store::local::home::RUNTIME_STATE_FILE_NAME),
        b"{}",
    )
    .unwrap();
    assert_eq!(
        observe_home_node(with_runtime.path()),
        PluginRetirementObservation::Unobserved
    );

    let with_keys = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(gents_store::local::home::keys_dir(with_keys.path())).unwrap();
    assert_eq!(
        observe_home_node(with_keys.path()),
        PluginRetirementObservation::Unobserved
    );

    #[cfg(unix)]
    {
        // Dangling symlinks at init.json or data/ must fail closed as Unobserved.
        let dangling_init = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            dangling_init.path().join("missing-target"),
            gents_store::local::home::init_config_path(dangling_init.path()),
        )
        .unwrap();
        assert_eq!(
            observe_home_node(dangling_init.path()),
            PluginRetirementObservation::Unobserved
        );

        let dangling_data = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            dangling_data.path().join("missing-data"),
            gents_store::local::home::default_data_dir(dangling_data.path()),
        )
        .unwrap();
        assert_eq!(
            observe_home_node(dangling_data.path()),
            PluginRetirementObservation::Unobserved
        );
    }
}
