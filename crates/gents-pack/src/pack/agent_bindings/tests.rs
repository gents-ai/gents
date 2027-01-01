use super::*;
use gents_lean_vocab::families::contracts_pack_installation_identity_plan as plan_family;
use gents_lean_vocab::families::contracts_pack_installation_identity_reference as reference_family;
use gents_lean_vocab::family::recode;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use serde_json::json;
use std::sync::Arc;

#[derive(serde::Serialize, serde::Deserialize)]
struct BindingRow {
    slot: String,
    creation_nonce: String,
    agent_did: String,
}

fn decode_bindings(rows: &[BindingRow]) -> Result<PackAgentBindings> {
    let mut bindings = PackAgentBindings::new();
    for row in rows {
        anyhow::ensure!(
            bindings
                .insert(
                    row.slot.clone(),
                    AgentIdentityBinding {
                        creation_nonce: row.creation_nonce.clone(),
                        agent_did: row.agent_did.clone(),
                    }
                )
                .is_none(),
            "duplicate binding slot"
        );
    }
    Ok(bindings)
}

fn encode_bindings(bindings: &PackAgentBindings) -> Vec<BindingRow> {
    bindings
        .iter()
        .map(|(slot, binding)| BindingRow {
            slot: slot.clone(),
            creation_nonce: binding.creation_nonce.clone(),
            agent_did: binding.agent_did.clone(),
        })
        .collect()
}

#[test]
fn agent_slot_action_matches_lean() {
    gents_lean_vocab::families::pack_operations_agent_slot_action::replay(|i| {
        agent_slot_action(i.recorded, i.supplied, i.commit)
    });
}

#[test]
fn binding_plan_matches_lean() {
    gents_lean_vocab::families::contracts_pack_installation_identity_plan::replay(|i| {
        let recorded: Vec<BindingRow> = recode(&i.recorded);
        let provisioned: Vec<BindingRow> = recode(&i.provisioned);
        let actual = decode_bindings(&recorded).and_then(|recorded| {
            let provisioned = decode_bindings(&provisioned)?;
            plan_agent_bindings(&recorded, &i.requested, &provisioned)
        });
        match actual {
            Ok(plan) => plan_family::IdentityPlanResult {
                accepted: true,
                selected: recode(&encode_bindings(&plan.selected)),
                next_recorded: recode(&encode_bindings(&plan.recorded)),
            },
            Err(_) => plan_family::IdentityPlanResult {
                accepted: false,
                selected: Vec::new(),
                next_recorded: Vec::new(),
            },
        }
    });
}

fn manifest(name: &str) -> PackManifest {
    serde_json::from_value(json!({
        "manifest_version":1,"name":name,"namespace":"fixture","version":"1.0.0",
        "description":"Identity fixture","authors":["Fixture"],
        "assets":["README.md","config.json"],"config":"config.json",
        "inference_slots":[{"name":"model","description":"Model","agents":["worker"]}]
    }))
    .unwrap()
}

fn config(label: &str) -> Value {
    json!({"agents":[{
        "agent_slot":"worker","display_name":label,"inference_profile_id":"gents:inference-slot:model"
    }],"tasks":[{"task_id":"work","agent_did":"gents:agent-slot:worker","prompt_template":"Work"}],
    "agent_targets":[{"target_id":"worker-target","name":"Worker","target_node_did":"${GENTS_PACK_NODE_DID}","agent_did":"gents:agent-slot:worker"}]})
}

#[test]
fn offline_authoring_keeps_slots_out_of_canonical_agents() {
    let raw = config("Worker");
    let preview = load_pack_authoring_config(
        &manifest("one"),
        &PackInstallOptions {
            node_did: "did:test:node".into(),
        },
        &|_| Ok(serde_json::to_vec(&raw)?),
        &|_| None,
    )
    .unwrap();
    assert!(preview.documents.agents.is_empty());
    assert_eq!(preview.value["agents"][0]["agent_slot"], "worker");
    assert!(preview.value["agents"][0].get("agent_did").is_none());
    for invalid in [
        json!({"agent_slot":"worker","inference_profile_id":"gents:inference-slot:model","agent_did":"did:test:forged"}),
        json!({"agent_slot":"worker","inference_profile_id":"gents:inference-slot:model","unexpected":true}),
    ] {
        let mut value = raw.clone();
        value["agents"][0] = invalid;
        assert!(load_pack_authoring_config(
            &manifest("one"),
            &PackInstallOptions {
                node_did: "did:test:node".into()
            },
            &|_| Ok(serde_json::to_vec(&value)?),
            &|_| None
        )
        .is_err());
    }
}

#[test]
fn a_config_decoded_apart_from_its_manifest_reads_its_sidecars_and_holds_its_agents() {
    let options = PackInstallOptions {
        node_did: "did:test:node".into(),
    };
    let authored = json!({
        "agents": [{"agent_slot": "worker", "display_name": "Worker",
            "inference_profile_id": "gents:inference-slot:model"}],
        "contexts": [{"context_id": "worker-context", "display_name": "Worker",
            "system_prompt": "./agents/worker/system_prompt.md"}],
        "eval_definitions": [{
            "definition_id": "desk", "comparability_version": 1,
            "subject": {"kind": "agent", "inference_slots": ["engineer"]},
            "cases": ["./cases/dock.json"]
        }]
    });
    let case = json!({
        "case_id": "dock", "split": "train",
        "stages": [{"stage_id": "ask", "prompt": "Which pier?", "checks": []}]
    });
    let staged = |path: &str| -> Result<Vec<u8>> {
        match path {
            "agents/worker/system_prompt.md" => Ok(b"You run the dock.\n".to_vec()),
            "cases/dock.json" => Ok(serde_json::to_vec(&case)?),
            other => anyhow::bail!("nothing is staged at {other}"),
        }
    };
    let decoded =
        super::decode_pack_authoring_config(authored.clone(), &options, &staged, &|_| None)
            .unwrap();
    assert!(decoded.agents.is_empty());
    assert_eq!(
        decoded.contexts[0].system_prompt.as_deref(),
        Some("You run the dock.\n")
    );
    assert_eq!(decoded.eval_definitions[0].cases[0].case_id, "dock");

    let unstaged = super::decode_pack_authoring_config(
        authored.clone(),
        &options,
        &|path| anyhow::bail!("nothing is staged at {path}"),
        &|_| None,
    )
    .unwrap_err();
    assert!(
        format!("{unstaged:#}").contains("reading pack sidecar"),
        "{unstaged:#}"
    );

    let not_a_case = super::decode_pack_authoring_config(
        authored.clone(),
        &options,
        &|path| Ok(format!("./{path}").into_bytes()),
        &|_| None,
    )
    .unwrap_err();
    assert!(
        format!("{not_a_case:#}").contains("is not one EvalCase"),
        "{not_a_case:#}"
    );

    for (field, value, refusal) in [
        (
            "display_name",
            json!(7),
            "invalid value for agent template field",
        ),
        (
            "tags",
            json!("desk"),
            "invalid value for agent template field",
        ),
        ("unexpected", json!(true), "unknown agent template field"),
        ("updated_at", json!("now"), "agent template cannot author"),
        (
            "node_did",
            json!("did:test:other"),
            "agent template owner does not match",
        ),
    ] {
        let mut invalid = authored.clone();
        invalid["agents"][0][field] = value;
        let error =
            super::decode_pack_authoring_config(invalid, &options, &staged, &|_| None).unwrap_err();
        assert!(format!("{error:#}").contains(refusal), "{field}: {error:#}");
    }
}

async fn load(
    access: &ConfigAccess,
    node: &Arc<defra_node::Node>,
    root: &KeyIdentity,
    name: &str,
    label: &str,
) -> BoundPackConfig {
    let value = config(label);
    let actor = access.actor_did().unwrap();
    let local = ConfigAccess::local_as(node.clone(), identity::Did::new(&actor).unwrap());
    let provisioner = AgentProvisioner {
        node,
        runtime: root,
        actor: None,
        selected_agent_did: None,
        node_binding: None,
    };
    load_pack_install_config_with_provisioner(
        &local,
        &manifest(name),
        &PackInstallOptions {
            node_did: root.did().to_owned(),
        },
        &|_| Ok(serde_json::to_vec(&value)?),
        &|_| None,
        InstalledVia::Operator,
        Some(&provisioner),
    )
    .await
    .unwrap()
}

async fn install(
    access: &ConfigAccess,
    owner: &str,
    loaded: &BoundPackConfig,
) -> Result<super::super::InstallReport> {
    let mut identity =
        super::super::PackIdentity::new(&manifest("one"), "sha256:identity-fixture", vec![]);
    identity.installation_doc_id = loaded.installation_doc_id.clone();
    identity.agent_bindings = loaded.agent_bindings.clone();
    let bound_manifest = manifest_with_agent_bindings(&manifest("one"), &loaded.agent_bindings);
    let bound = super::super::bind_pack_install_config(
        &bound_manifest,
        &loaded.config,
        &BTreeMap::from([("model".into(), "profile".into())]),
    )?;
    super::super::install_pack_documents(
        access,
        owner,
        &identity,
        &bound,
        super::super::DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
}

pub(in crate::pack) async fn fixture() -> (
    tempfile::TempDir,
    KeyIdentity,
    Arc<defra_node::Node>,
    ConfigAccess,
) {
    let directory = tempfile::tempdir().unwrap();
    let root = KeyIdentity::load_or_create(directory.path().join("node.key"), None).unwrap();
    let user = KeyIdentity::load_or_create(directory.path().join("user.key"), None).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .with_node_identity_did(root.did())
            .with_node_acp_owner(root.did().to_owned())
            .with_http(defra_node::HttpConfig::with_listener(listener).unwrap())
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    let runtime_access =
        ConfigAccess::local_as(node.clone(), identity::Did::new(root.did()).unwrap());
    let user_did = identity::Did::new(user.did()).unwrap();
    gents_store::identity::GrantSet::OperatorUser
        .grant(&runtime_access, &user_did)
        .await
        .unwrap();
    let access = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(
            format!("http://{address}/api/v0/graphql"),
            user.did(),
        )
        .with_client_signing_capability(user.client_signing_capability().unwrap())
        .unwrap()
        .with_client_signed_agent_creates(),
    );
    let seed = gents_documents::DesiredStateApplyPlan::new(vec![
        (gents_store::collection::Collection::Node, json!({"node_did":root.did()})),
        (gents_store::collection::Collection::InferenceBackend, json!({"node_did":root.did(),"backend_id":"backend","name":"Local","provider_kind":"OpenAiCompatible","endpoint":"http://127.0.0.1:8000/v1","auth":{"kind":"unauthenticated"}})),
        (gents_store::collection::Collection::InferenceProfile, json!({"node_did":root.did(),"profile_id":"profile","backend_id":"backend","model_name":"model"})),
    ].into_iter().map(|(collection, value)| gents_documents::DesiredStateApplyDocument { collection, add:value.clone(), update:value }).collect()).unwrap();
    access
        .transact_write("test.pack_identity.seed", |txn| {
            let seed = &seed;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    seed,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
    (directory, root, node, access)
}

#[nuclei::test]
async fn installed_agents_reuse_bindings_and_reject_stale_preparation() {
    let (_directory, root, node, access) = fixture().await;
    let first = load(&access, &node, &root, "one", "Worker").await;
    let competing = load(&access, &node, &root, "one", "Worker").await;
    assert_ne!(first.agent_bindings, competing.agent_bindings);
    let report = install(&access, root.did(), &first).await.unwrap();
    assert_eq!(
        report.agents.get("worker"),
        Some(&first.agent_bindings["worker"].agent_did)
    );
    assert!(install(&access, root.did(), &competing).await.is_err());
    let upgraded = load(&access, &node, &root, "one", "Renamed").await;
    assert_eq!(first.agent_bindings, upgraded.agent_bindings);
    install(&access, root.did(), &upgraded).await.unwrap();
    let another_install = load(&access, &node, &root, "two", "Renamed").await;
    assert_ne!(first.agent_bindings, another_install.agent_bindings);
    let expected = &first.agent_bindings["worker"];
    let actual = access.execute("{ Agent { agent_did creation_nonce display_name } Task { agent_did } AgentTarget { agent_did } PackInstallation { agent_bindings } }").await.unwrap();
    assert_eq!(actual["data"]["Agent"].as_array().unwrap().len(), 1);
    assert_eq!(actual["data"]["Agent"][0]["agent_did"], expected.agent_did);
    assert_eq!(
        actual["data"]["Agent"][0]["creation_nonce"],
        expected.creation_nonce
    );
    assert_eq!(actual["data"]["Agent"][0]["display_name"], "Renamed");
    assert_eq!(actual["data"]["Task"][0]["agent_did"], expected.agent_did);
    assert_eq!(
        actual["data"]["AgentTarget"][0]["agent_did"],
        expected.agent_did
    );
    assert_eq!(
        actual["data"]["PackInstallation"][0]["agent_bindings"],
        serde_json::to_value(&first.agent_bindings).unwrap()
    );
    let stale = load(&access, &node, &root, "one", "Stale").await;
    super::super::remove_pack(
        &access,
        root.did(),
        "fixture/one",
        super::super::DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    assert!(install(&access, root.did(), &stale).await.is_err());
    node.shutdown().await.expect("node shutdown");
}

/// Slots and removals read the documents admitted under their Node.
#[nuclei::test]
async fn slots_and_removals_read_admitted_documents() {
    let (_directory, root, node, access) = fixture().await;
    let installed = load(&access, &node, &root, "one", "Worker").await;
    install(&access, root.did(), &installed).await.unwrap();
    let expected = &installed.agent_bindings["worker"];
    let runtime_access = ConfigAccess::local_as(node.clone(), root.did().parse().unwrap());
    let unrelated = nuclei::task::spawn_blocking(|| {
        gents_store::test_support::test_identity("elsewhere-pack-rows")
    })
    .await;
    gents_store::identity::GrantSet::AgentBaseline
        .grant(&runtime_access, &unrelated.did().parse().unwrap())
        .await
        .unwrap();
    let ConfigAccess::Graphql(endpoint) = &access else {
        unreachable!("the fixture's User is an HTTP client");
    };
    let foreign = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(endpoint.url(), unrelated.did())
            .with_client_signing_capability(unrelated.client_signing_capability().unwrap())
            .unwrap(),
    );
    for (collection, sdl, input) in [
        (
            "Agent",
            gents_protocol::schemas::AGENT,
            json!({"agent_did": unrelated.did(), "node_did": root.did(), "creation_nonce": "elsewhere", "context_id": "elsewhere"}),
        ),
        (
            "AgentContext",
            gents_protocol::schemas::AGENT_CONTEXT,
            json!({"node_did": root.did()}),
        ),
        (
            "Tools",
            gents_protocol::schemas::TOOLS,
            json!({"node_did": root.did()}),
        ),
    ] {
        let doc = foreign
            .transact_write("test.pack.create", |txn| {
                let input = json!({"input": input});
                Box::pin(async move {
                    let created = txn
                        .execute_client_signed_create(
                            &format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"),
                            &input,
                            sdl,
                        )
                        .await?;
                    Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(
                        &created, collection,
                    )?)
                })
            })
            .await
            .unwrap();
        for reader in [root.did().to_owned(), access.actor_did().unwrap()] {
            foreign
                .add_actor_relationship(collection, &doc, "reader", &reader.parse().unwrap())
                .await
                .unwrap();
        }
    }
    let variable = agent_binding_variable("worker");
    for access in [&access, &runtime_access] {
        let bound = explicit_binding(access, root.did(), "fixture/one", "worker", &|name| {
            (name == variable).then(|| expected.agent_did.clone())
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&bound, expected);
    }
    let refused = explicit_binding(
        &runtime_access,
        root.did(),
        "fixture/one",
        "worker",
        &|name| (name == variable).then(|| unrelated.did().to_owned()),
    )
    .await
    .unwrap_err();
    assert!(
        refused.to_string().contains("is not an Agent of this node"),
        "{refused:#}"
    );
    let selections = super::super::visible_plugin_selections(
        &runtime_access,
        root.did(),
        &std::collections::BTreeSet::from(["fixture/plugin".to_owned()]),
    )
    .await
    .unwrap();
    assert!(selections.is_empty(), "{selections:?}");
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn dependency_reference_matches_lean() {
    gents_lean_vocab::families::contracts_pack_installation_identity_reference::replay(|i| {
        let actual = (|| -> Result<AgentIdentityBinding> {
            let mut available = BTreeMap::new();
            for dependency in &i.available {
                let rows: Vec<BindingRow> = recode(&dependency.bindings);
                anyhow::ensure!(
                    available
                        .insert(dependency.coordinate.clone(), decode_bindings(&rows)?)
                        .is_none(),
                    "duplicate dependency coordinate"
                );
            }
            resolve_dependency_binding(&i.declared, &available, &i.dependency, &i.slot).cloned()
        })();
        actual
            .ok()
            .map(|binding| reference_family::ResolvedBinding {
                creation_nonce: binding.creation_nonce,
                agent_did: binding.agent_did,
            })
    });
}

fn archive(manifest: &PackManifest, config: &Value) -> super::super::archive::PackArchive {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("manifest.json"),
        serde_json::to_vec(manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(
        directory.path().join("config.json"),
        serde_json::to_vec(config).unwrap(),
    )
    .unwrap();
    std::fs::write(
        directory.path().join("README.md"),
        "# Fixture\n\n## Usage\nFixture",
    )
    .unwrap();
    let (bytes, _) = super::super::archive::pack_dir(directory.path()).unwrap();
    super::super::archive::PackArchive::from_bytes(&bytes).unwrap()
}

#[nuclei::test]
async fn review_resolves_slots_without_a_provisioning_endpoint() {
    let (_directory, root, node, access) = fixture().await;
    let dependency = archive(&manifest("dependency"), &config("Dependency worker"));
    let mut parent = manifest("parent");
    parent.metadata.dependencies = vec!["fixture/dependency".into()];
    let mut authored = config("Parent worker");
    authored["tasks"][0]["task_id"] = json!("parent-work");
    authored["tasks"][0]["agent_did"] = json!("gents:agent-slot:fixture/dependency#worker");
    authored["agent_targets"][0]["target_id"] = json!("parent-target");
    let archive = archive(&parent, &authored);
    let target = crate::pack::InstallTarget {
        access: &access,
        owner: root.did(),
        plugin_home: None,
    };
    let graph = crate::pack::PackGraphInputs {
        dependencies: &[&dependency],
        requested: &BTreeMap::from([("model".into(), "profile".into())]),
        environment: &|_| None,
        overrides: &Default::default(),
    };
    let review =
        super::super::installation::prepare_document_pack_review(&target, &archive, &graph)
            .await
            .unwrap();
    let parent = &review.agent_bindings["worker"];
    let dependency = &review.dependencies[0].agent_bindings["worker"];
    assert_ne!(parent.agent_did, dependency.agent_did);
    assert_eq!(review.config.tasks[0].agent_did, dependency.agent_did);
    assert_eq!(review.config.agents[0].agent_did, parent.agent_did);
    let documents =
        super::super::install_review::documents_by_slot(&review, &Default::default()).unwrap();
    let task = documents
        .iter()
        .find(|document| document["id"] == "parent-work")
        .unwrap();
    assert_eq!(task["content"]["agent_did"], "fixture/dependency#worker");
    let agent = documents
        .iter()
        .find(|document| document["collection"] == "Agent")
        .unwrap();
    assert_eq!(agent["id"], "worker");
    assert!(agent["content"].get("creation_nonce").is_none());
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn dependency_slot_is_provisioned_once_and_owned_by_its_installation() {
    let (_directory, root, node, access) = fixture().await;
    let dependency = archive(&manifest("dependency"), &config("Dependency worker"));
    let mut root_manifest = manifest("scenario");
    root_manifest.metadata.inference_slots.clear();
    root_manifest.metadata.dependencies = vec!["fixture/dependency".into()];
    let raw = json!({"tasks":[{"task_id":"dependent","agent_did":"gents:agent-slot:fixture/dependency#worker","prompt_template":"Execute"}]});
    let root_archive = archive(&root_manifest, &raw);
    let local = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(access.actor_did().unwrap()).unwrap(),
    );
    let provisioner = AgentProvisioner {
        node: &node,
        runtime: &root,
        actor: None,
        selected_agent_did: None,
        node_binding: None,
    };
    let prepared = super::super::installation::prepare_document_pack_archive_inputs(
        &crate::pack::InstallTarget {
            access: &local,
            owner: root.did(),
            plugin_home: None,
        },
        &root_archive,
        &crate::pack::PackGraphInputs { dependencies: &[&dependency], requested: &BTreeMap::from([("model".into(), "profile".into())]), environment: // A binding given to this install names a slot of the root pack: the
        // dependency's same-named slot does not inherit it, so this DID,
        // which is no Agent of the node, is never looked up.
        &|name| {
            (name == agent_binding_variable("worker")).then(|| "did:key:not-an-agent".to_owned())
        }, overrides: &Default::default() },
        InstalledVia::Operator,
        false,
        super::super::installation::Preparation::Install(Some(&provisioner)),
    )
    .await
    .unwrap();
    let expected = &prepared.dependencies[0].agent_bindings["worker"];
    assert!(prepared.agent_bindings.is_empty());
    assert_eq!(prepared.config.tasks[0].agent_did, expected.agent_did);
    let expected_did = expected.agent_did.clone();
    let (report, _) = super::super::install_prepared_document_graph(
        &crate::pack::InstallTarget {
            access: &access,
            owner: root.did(),
            plugin_home: None,
        },
        &root_archive,
        &prepared,
        crate::pack::DocumentGraphPolicy {
            drift: super::super::DriftPolicy::Refuse,
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
        false,
        true,
    )
    .await
    .unwrap();
    assert_eq!(
        report.agents.get("fixture/dependency#worker"),
        Some(&expected_did)
    );
    let rows = access.execute("{ Agent { agent_did } Task(filter: { task_id: { _eq: \"dependent\" } }) { agent_did } PackInstallation { coordinate agent_bindings } }").await.unwrap();
    assert_eq!(rows["data"]["Agent"].as_array().unwrap().len(), 1);
    assert_eq!(rows["data"]["Agent"][0]["agent_did"], expected_did);
    assert_eq!(rows["data"]["Task"][0]["agent_did"], expected_did);
    let records = rows["data"]["PackInstallation"].as_array().unwrap();
    let own = records
        .iter()
        .find(|row| row["coordinate"] == "fixture/scenario")
        .unwrap();
    let dependency = records
        .iter()
        .find(|row| row["coordinate"] == "fixture/dependency")
        .unwrap();
    assert!(own["agent_bindings"].is_null());
    assert_eq!(
        dependency["agent_bindings"]["worker"]["agent_did"],
        expected_did
    );
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn workspace_callback_agent_slots_bind_writer_integrator_and_readers() {
    let bindings = PackAgentBindings::from([
        (
            "writer".into(),
            AgentIdentityBinding {
                agent_did: "did:key:writer".into(),
                creation_nonce: "writer-nonce".into(),
            },
        ),
        (
            "integrator".into(),
            AgentIdentityBinding {
                agent_did: "did:key:integrator".into(),
                creation_nonce: "integrator-nonce".into(),
            },
        ),
        (
            "reviewer".into(),
            AgentIdentityBinding {
                agent_did: "did:key:reviewer".into(),
                creation_nonce: "reviewer-nonce".into(),
            },
        ),
    ]);
    let mut callback = json!({"workspace_agents":{
        "writer_agent_did":"gents:agent-slot:writer",
        "integrator_agent_did":"gents:agent-slot:integrator",
        "readers":[{"agent_did":"gents:agent-slot:reviewer"}]
    }});
    rewrite_references(&mut callback, &bindings).unwrap();
    assert_eq!(
        callback["workspace_agents"]["writer_agent_did"],
        bindings["writer"].agent_did
    );
    assert_eq!(
        callback["workspace_agents"]["integrator_agent_did"],
        bindings["integrator"].agent_did
    );
    assert_eq!(
        callback["workspace_agents"]["readers"][0]["agent_did"],
        bindings["reviewer"].agent_did
    );
    let mut invalid = json!({"unknown":"gents:agent-slot:writer"});
    assert!(rewrite_references(&mut invalid, &bindings).is_err());
}

/// An agent binding is an argument of one install: the process environment
/// never supplies it, while it still supplies an ordinary install variable.
#[test]
fn an_agent_binding_is_never_read_from_the_process_environment() {
    let variable = agent_binding_variable("ambient-worker");
    assert_eq!(variable, "GENTS_PACK_BIND_AGENT_AMBIENT_WORKER");
    let _binding = gents_store::test_support::EnvVarGuard::set(
        "GENTS_PACK_BIND_AGENT_AMBIENT_WORKER",
        "did:key:ambient",
    );
    let _plain =
        gents_store::test_support::EnvVarGuard::set("GENTS_FIXTURE_INSTALL_PLAIN", "plain");
    let value = |variables: &gents_protocol::operations::pack::PackVariables, name: &str| {
        crate::operations::pack::install_value(
            gents_protocol::operations::pack::PackActor::User,
            variables,
            &crate::operations::pack::InstallEnvironment::Installer,
            name,
        )
    };
    let none = Default::default();
    assert_eq!(value(&none, &variable), None);
    assert_eq!(
        value(&none, "GENTS_FIXTURE_INSTALL_PLAIN").as_deref(),
        Some("plain")
    );
    let given = crate::pack::install_flow::supplied_variables(
        &[],
        &["ambient-worker=did:key:given".to_owned()],
    )
    .unwrap();
    assert_eq!(value(&given, &variable).as_deref(), Some("did:key:given"));
}

#[test]
fn root_eval_definitions_preserve_subject_slot_references_while_other_collections_reject_unknowns()
{
    let bindings = PackAgentBindings::new();
    let mut valid = json!({
        "eval_definitions": [{
            "definition_id": "bench",
            "subject": {
                "subject_fixtures": [{
                    "documents": {
                        "agent_targets": [{ "agent_did": "gents:agent-slot:engineer" }]
                    }
                }]
            }
        }]
    });
    validate_slot_references(&valid, &[], &[], None).unwrap();
    rewrite_references(&mut valid, &bindings).unwrap();
    assert_eq!(
        valid["eval_definitions"][0]["subject"]["subject_fixtures"][0]["documents"]
            ["agent_targets"][0]["agent_did"],
        "gents:agent-slot:engineer"
    );

    let mut invalid = valid;
    invalid["agent_targets"] = json!([{ "agent_did": "gents:agent-slot:engineer" }]);
    assert!(validate_slot_references(&invalid, &[], &[], None).is_err());
    assert!(rewrite_references(&mut invalid, &bindings).is_err());
}
