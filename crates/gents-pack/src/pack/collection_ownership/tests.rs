use std::collections::BTreeMap;

use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_store::collection::Collection;
use gents_store::config_client::{collection_schema_contract_digest, ConfigAccess};
use gents_store::identity::NodeIdentity;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::*;
use crate::pack::archive::{pack_dir, PackArchive};
use crate::pack::{
    apply_pack_graph_schemas_for_prepared, install_prepared_document_graph_with_finality,
    prepare_document_pack_archive_with_runtime, remove_pack, DocumentGraphPolicy, DriftPolicy,
    InstallTarget, PackGraphInputs, PackInferenceBindings,
};

#[test]
fn admit_collection_matches_lean() {
    gents_lean_vocab::families::pack_collection_ownership_admit_collection::replay::<
        CollectionInstallOutcome,
        LiveCollectionState,
    >(|input| admit_collection(input.is_runtime, input.live));
}

#[test]
fn removal_decision_matches_lean() {
    gents_lean_vocab::families::pack_collection_ownership_removal_decision::replay::<
        CollectionRemovalOutcome,
    >(|input| {
        removal_decision(
            input.with_collections,
            input.is_runtime,
            input.exists_on_node,
            input.pack_owned,
            input.other_pack_users,
            input.other_node_users,
        )
    });
}

fn sdl_for(name: &str, version: &str) -> String {
    match version {
        "v1" => format!("type {name} {{ message: String }}"),
        "v2" => format!("type {name} {{ message: Int }}"),
        other => panic!("unexpected schema tag {other:?}"),
    }
}

fn digest_of_sdl(sdl: &str) -> String {
    let parsed = query::parse_sdl(sdl).unwrap();
    collection_schema_contract_digest(&serde_json::to_value(&parsed[0]).unwrap()).unwrap()
}

fn digest_tag_for(collection: &str, digest: &str) -> String {
    for tag in ["v1", "v2"] {
        if digest_of_sdl(&sdl_for(collection, tag)) == digest {
            return tag.to_owned();
        }
    }
    panic!("unrecognized schema digest {digest} for {collection}")
}

fn build_pack_archive(
    coordinate: &str,
    collections: &[(String, String)],
    dependencies: &[String],
    tools_id: &str,
    tools_display_name: &str,
) -> PackArchive {
    let (namespace, name) = crate::pack::registry::split_pack_coordinate(coordinate);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("README.md"), "# Test Pack\n").unwrap();
    let mut assets = vec!["README.md".to_owned(), "pack_config.json".to_owned()];
    let mut schemas = Vec::new();
    if !collections.is_empty() {
        std::fs::create_dir_all(dir.path().join("schemas")).unwrap();
        for (index, (col_name, sdl)) in collections.iter().enumerate() {
            let rel = format!("schemas/col_{index}_{}.graphql", col_name.to_lowercase());
            std::fs::write(dir.path().join(&rel), sdl).unwrap();
            assets.push(rel.clone());
            schemas.push(rel);
        }
    }
    let config = json!({
    "tools": [{
            "tools_id": tools_id,
            "node_did": "${GENTS_PACK_NODE_DID}",
            "display_name": tools_display_name,
        }]
    });
    std::fs::write(
        dir.path().join("pack_config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let manifest = json!({
        "manifest_version": 1,
        "name": name,
        "namespace": namespace,
        "version": "1.0.0",
        "description": "Collection ownership test pack",
        "authors": ["Test"],
        "assets": assets,
        "dependencies": dependencies,
        "config": "pack_config.json",
        "schemas": schemas,
    });
    std::fs::write(
        dir.path().join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let (bytes, _) = pack_dir(dir.path()).unwrap();
    PackArchive::from_bytes(&bytes).unwrap()
}

async fn install_archive_graph(
    access: &ConfigAccess,
    node: &std::sync::Arc<defra_node::Node>,
    runtime: &gents_store::identity::KeyIdentity,
    root: &PackArchive,
    dependencies: &[&PackArchive],
) -> anyhow::Result<()> {
    let owner = runtime.did();
    let local_user = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(access.actor_did().unwrap())?,
    );
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner)?);
    let mut prepared = prepare_document_pack_archive_with_runtime(
        &InstallTarget {
            access: &local_user,
            owner,
            plugin_home: None,
        },
        root,
        &PackGraphInputs {
            dependencies,
            requested: &PackInferenceBindings::new(),
            environment: &|_| None,
            overrides: &BTreeMap::new(),
        },
        runtime,
    )
    .await
    .map_err(crate::pack::PackChangeError::into_anyhow)?;
    let root_coordinate = format!(
        "{}/{}",
        root.manifest().metadata.namespace,
        root.manifest().name
    );
    let applied_schemas =
        apply_pack_graph_schemas_for_prepared(&node_access, owner, root, &prepared).await?;
    prepared.sync_applied_collections(&root_coordinate, &applied_schemas);
    match install_prepared_document_graph_with_finality(
        &InstallTarget {
            access,
            owner,
            plugin_home: None,
        },
        root,
        &prepared,
        DocumentGraphPolicy {
            drift: DriftPolicy::Refuse,
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
        false,
        true,
    )
    .await
    {
        Ok(_) => Ok(()),
        Err((error, rejected)) => {
            if rejected {
                applied_schemas.rollback(&node_access).await?;
            }
            Err((*error).into_anyhow())
        }
    }
}

async fn seed_tools_doc(access: &ConfigAccess, owner: &str, tools_id: &str, display_name: &str) {
    let doc = json!({
        "tools_id": tools_id,
        "node_did": owner,
        "display_name": display_name,
    });
    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::Tools,
        add: doc.clone(),
        update: doc,
    }])
    .unwrap();
    access
        .transact_write("test.collection_ownership.seed_tools", |txn| {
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
}

async fn seed_event_source(access: &ConfigAccess, owner: &str, id: &str, collection: &str) {
    let doc = json!({
        "event_source_id": id,
        "node_did": owner,
        "source_collection": collection,
        "event_kind": "created",
    });
    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::EventSource,
        add: doc.clone(),
        update: doc,
    }])
    .unwrap();
    access
        .transact_write("test.collection_ownership.seed_event_source", |txn| {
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LifecycleAction {
    Install,
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LifecycleOutcome {
    Installed,
    RefusedRuntime,
    RefusedConflict,
    RolledBack,
    Removed,
    NotInstalled,
}

#[nuclei::test]
async fn collection_lifecycle_conforms_to_lean() {
    use gents_lean_vocab::families::pack_collection_lifecycle as family;

    for case in family::cases::<LifecycleAction, LifecycleOutcome>() {
        let (_dir, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
        let owner = runtime.did();
        let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());

        for pre in &case.input.pre_existing {
            node_access
                .add_collection(&sdl_for(&pre.name, &pre.schema_digest))
                .await
                .unwrap();
        }

        let mut outcomes = Vec::new();
        for (step_idx, step) in case.input.steps.iter().enumerate() {
            match step.action {
                LifecycleAction::Install => {
                    assert!(
                        !step.packs.is_empty() && step.packs.len() <= 2,
                        "script {:?} step {step_idx} has {} packs",
                        case.input.name,
                        step.packs.len()
                    );
                    let archives: Vec<PackArchive> = if step.packs.len() == 2 {
                        let dep = &step.packs[0];
                        let root = &step.packs[1];
                        let dep_cols: Vec<_> = dep
                            .collections
                            .iter()
                            .map(|c| (c.name.clone(), sdl_for(&c.name, &c.schema_digest)))
                            .collect();
                        let root_cols: Vec<_> = root
                            .collections
                            .iter()
                            .map(|c| (c.name.clone(), sdl_for(&c.name, &c.schema_digest)))
                            .collect();
                        let dep_tools = format!("tools-{}", dep.coordinate.replace('/', "-"));
                        let root_tools = format!("tools-{}", root.coordinate.replace('/', "-"));
                        if !step.commit_succeeds {
                            seed_tools_doc(&access, owner, &root_tools, "Pre-existing conflicting")
                                .await;
                        }
                        vec![
                            build_pack_archive(
                                &dep.coordinate,
                                &dep_cols,
                                &[],
                                &dep_tools,
                                "Dep Tools",
                            ),
                            build_pack_archive(
                                &root.coordinate,
                                &root_cols,
                                std::slice::from_ref(&dep.coordinate),
                                &root_tools,
                                "Root Tools",
                            ),
                        ]
                    } else {
                        let root = &step.packs[0];
                        let root_cols: Vec<_> = root
                            .collections
                            .iter()
                            .map(|c| (c.name.clone(), sdl_for(&c.name, &c.schema_digest)))
                            .collect();
                        let root_tools = format!("tools-{}", root.coordinate.replace('/', "-"));
                        if !step.commit_succeeds {
                            seed_tools_doc(&access, owner, &root_tools, "Pre-existing conflicting")
                                .await;
                        }
                        vec![build_pack_archive(
                            &root.coordinate,
                            &root_cols,
                            &[],
                            &root_tools,
                            "Root Tools",
                        )]
                    };
                    let (root, deps): (&PackArchive, Vec<&PackArchive>) = if archives.len() == 2 {
                        (&archives[1], vec![&archives[0]])
                    } else {
                        (&archives[0], vec![])
                    };
                    let outcome = match install_archive_graph(&access, &node, &runtime, root, &deps)
                        .await
                    {
                        Ok(()) => LifecycleOutcome::Installed,
                        Err(error) => {
                            match gents_protocol::error_chain::find_source::<CollectionOwnershipError>(
                                error.as_ref(),
                            ) {
                                Some(CollectionOwnershipError::RuntimeCollision { .. }) => {
                                    LifecycleOutcome::RefusedRuntime
                                }
                                Some(CollectionOwnershipError::SchemaConflict { .. }) => {
                                    LifecycleOutcome::RefusedConflict
                                }
                                None => LifecycleOutcome::RolledBack,
                            }
                        }
                    };
                    outcomes.push(outcome);
                }
                LifecycleAction::Remove => {
                    for (user_idx, col) in step.external_users.iter().enumerate() {
                        seed_event_source(
                            &access,
                            owner,
                            &format!("ext-{step_idx}-{user_idx}"),
                            col,
                        )
                        .await;
                    }
                    let declared = if step.with_collections {
                        pack_collections(&node_access, None, owner, &step.coordinate)
                            .await
                            .ok()
                    } else {
                        None
                    };
                    let outcome = match remove_pack(
                        &access,
                        owner,
                        &step.coordinate,
                        DriftPolicy::Refuse,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    {
                        Ok(_) => {
                            if let Some(declared) = declared {
                                remove_unused_collections(&node_access, None, owner, &declared)
                                    .await
                                    .unwrap();
                            }
                            LifecycleOutcome::Removed
                        }
                        Err(_) => LifecycleOutcome::NotInstalled,
                    };
                    outcomes.push(outcome);
                }
            }
        }

        let mut live: Vec<String> = node_access
            .collection_names()
            .await
            .unwrap()
            .into_iter()
            .filter(|name| !gents_store::schema::catalog::is_runtime_collection(name))
            .collect();
        live.sort();

        let records = list_pack_collection_records(&node_access, owner)
            .await
            .unwrap();
        let mut installations: Vec<family::PackRecord> = records
            .into_iter()
            .map(|(coordinate, cols)| {
                let mut collections: Vec<family::RecordedCollection> = cols
                    .into_iter()
                    .map(|entry| family::RecordedCollection {
                        schema_digest: digest_tag_for(&entry.name, &entry.schema_digest),
                        name: entry.name,
                        pack_owned: entry.pack_owned,
                    })
                    .collect();
                collections.sort_by(|a, b| a.name.cmp(&b.name));
                family::PackRecord {
                    coordinate,
                    collections,
                }
            })
            .collect();
        installations.sort_by(|a, b| a.coordinate.cmp(&b.coordinate));

        case.check(family::CollectionScriptResult {
            outcomes,
            live,
            installations,
        });
        node.shutdown().await.unwrap();
    }
}

#[nuclei::test]
async fn shared_collection_preserves_data_across_co_owner_removal_and_cleans_up_on_last() {
    let (_dir, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());

    let shared_sdl = "type SharedNote { title: String }";
    let pack_a = build_pack_archive(
        "acme/alpha",
        &[("SharedNote".into(), shared_sdl.into())],
        &[],
        "alpha-tools",
        "Alpha",
    );
    let pack_b = build_pack_archive(
        "beta/bravo",
        &[("SharedNote".into(), shared_sdl.into())],
        &[],
        "bravo-tools",
        "Bravo",
    );

    install_archive_graph(&access, &node, &runtime, &pack_a, &[])
        .await
        .unwrap();
    node_access
        .write(
            "test.seed_shared_note",
            r#"mutation { create_SharedNote(input: { title: "preserve me" }) { _docID } }"#,
        )
        .await
        .unwrap();

    install_archive_graph(&access, &node, &runtime, &pack_b, &[])
        .await
        .unwrap();

    // Remove pack A with collection cleanup: pack B still co-owns SharedNote,
    // so both the collection and its data remain intact.
    let declared_a = pack_collections(&node_access, None, owner, "acme/alpha")
        .await
        .unwrap();
    assert!(declared_a.created.contains("SharedNote"));
    remove_pack(
        &access,
        owner,
        "acme/alpha",
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let cleanup_a = remove_unused_collections(&node_access, None, owner, &declared_a)
        .await
        .unwrap();
    assert_eq!(cleanup_a.len(), 1);
    assert!(!cleanup_a[0].removed, "{cleanup_a:?}");
    assert!(
        cleanup_a[0].kept_for[0]
            .user
            .contains("installed pack beta/bravo declares it"),
        "{cleanup_a:?}"
    );
    let rows = node_access
        .execute("{ SharedNote { title } }")
        .await
        .unwrap();
    assert_eq!(
        rows["data"]["SharedNote"],
        json!([{"title": "preserve me"}])
    );

    // Removing the last owner (pack B) with --with-collections now cleans up
    // SharedNote cleanly without needing a local home directory.
    let declared_b = pack_collections(&node_access, None, owner, "beta/bravo")
        .await
        .unwrap();
    assert!(
        declared_b.created.contains("SharedNote"),
        "co-ownership carries pack_owned to beta/bravo"
    );
    remove_pack(
        &access,
        owner,
        "beta/bravo",
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let cleanup_b = remove_unused_collections(&node_access, None, owner, &declared_b)
        .await
        .unwrap();
    assert_eq!(cleanup_b.len(), 1);
    assert!(cleanup_b[0].removed, "{cleanup_b:?}");
    assert_eq!(cleanup_b[0].documents_removed, Some(1));
    assert!(node.get_collection("SharedNote").unwrap().is_none());

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn incompatible_schema_conflict_names_existing_owner_and_publishes_nothing() {
    let (_dir, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());

    let pack_a = build_pack_archive(
        "acme/alpha",
        &[(
            "SharedNote".into(),
            "type SharedNote { title: String }".into(),
        )],
        &[],
        "alpha-tools",
        "Alpha",
    );
    install_archive_graph(&access, &node, &runtime, &pack_a, &[])
        .await
        .unwrap();
    node_access
        .write(
            "test.seed_note",
            r#"mutation { create_SharedNote(input: { title: "intact" }) { _docID } }"#,
        )
        .await
        .unwrap();

    // Pack B declares a brand-new collection BEFORE the conflicting one;
    // pre-publish validation must refuse before publishing BrandNew.
    let pack_b = build_pack_archive(
        "beta/bravo",
        &[
            ("BrandNew".into(), "type BrandNew { label: String }".into()),
            ("SharedNote".into(), "type SharedNote { title: Int }".into()),
        ],
        &[],
        "bravo-tools",
        "Bravo",
    );
    let error = install_archive_graph(&access, &node, &runtime, &pack_b, &[])
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("beta/bravo"), "{message}");
    assert!(message.contains("SharedNote"), "{message}");
    assert!(message.contains("acme/alpha"), "{message}");
    assert!(message.contains("Nothing was published"), "{message}");
    assert!(
        node.get_collection("BrandNew").unwrap().is_none(),
        "no schema may be published when a later collection conflicts"
    );
    let rows = node_access
        .execute("{ SharedNote { title } }")
        .await
        .unwrap();
    assert_eq!(rows["data"]["SharedNote"], json!([{"title": "intact"}]));

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn cross_pack_document_ownership_refusal_rolls_back_new_collection_and_keeps_shared_data() {
    let (_dir, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());

    let shared_sdl = "type SharedNote { title: String }";
    let owner_pack = build_pack_archive(
        "acme/demo",
        &[("SharedNote".into(), shared_sdl.into())],
        &[],
        "shared-tools",
        "Acme",
    );
    install_archive_graph(&access, &node, &runtime, &owner_pack, &[])
        .await
        .unwrap();
    node_access
        .write(
            "test.seed_note_3537",
            r#"mutation { create_SharedNote(input: { title: "keep" }) { _docID } }"#,
        )
        .await
        .unwrap();

    let intruder = build_pack_archive(
        "other/demo",
        &[
            ("SharedNote".into(), shared_sdl.into()),
            (
                "IntruderOnly".into(),
                "type IntruderOnly { v: String }".into(),
            ),
        ],
        &[],
        "shared-tools",
        "Other",
    );
    let error = install_archive_graph(&access, &node, &runtime, &intruder, &[])
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("shared-tools")
            || format!("{error:#}").contains("belongs to pack"),
        "{error:#}"
    );
    assert!(
        node.get_collection("IntruderOnly").unwrap().is_none(),
        "newly published collection must be rolled back on confirmed document rejection"
    );
    assert!(
        node.get_collection("SharedNote").unwrap().is_some(),
        "shared collection must survive another pack's rejected install"
    );
    let rows = node_access
        .execute("{ SharedNote { title } }")
        .await
        .unwrap();
    assert_eq!(rows["data"]["SharedNote"], json!([{"title": "keep"}]));

    node.shutdown().await.unwrap();
}

fn build_pack_archive_with_patches(
    coordinate: &str,
    collections: &[(String, String)],
    patches: &[(String, String)],
    dependencies: &[String],
    tools_id: &str,
    tools_display_name: &str,
) -> PackArchive {
    let (namespace, name) = crate::pack::registry::split_pack_coordinate(coordinate);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("README.md"), "# Test Pack\n").unwrap();
    let mut assets = vec!["README.md".to_owned(), "pack_config.json".to_owned()];
    let mut schemas = Vec::new();
    if !collections.is_empty() || !patches.is_empty() {
        std::fs::create_dir_all(dir.path().join("schemas")).unwrap();
    }
    for (index, (col_name, sdl)) in collections.iter().enumerate() {
        let rel = format!("schemas/col_{index}_{}.graphql", col_name.to_lowercase());
        std::fs::write(dir.path().join(&rel), sdl).unwrap();
        assets.push(rel.clone());
        schemas.push(rel);
    }
    for (file_name, body) in patches {
        let rel = format!("schemas/{file_name}");
        std::fs::write(dir.path().join(&rel), body).unwrap();
        assets.push(rel);
    }
    let config = json!({
    "tools": [{
            "tools_id": tools_id,
            "node_did": "${GENTS_PACK_NODE_DID}",
            "display_name": tools_display_name,
        }]
    });
    std::fs::write(
        dir.path().join("pack_config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let manifest = json!({
        "manifest_version": 1,
        "name": name,
        "namespace": namespace,
        "version": "1.0.0",
        "description": "Collection ownership patch test pack",
        "authors": ["Test"],
        "assets": assets,
        "dependencies": dependencies,
        "config": "pack_config.json",
        "schemas": schemas,
    });
    std::fs::write(
        dir.path().join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let (bytes, _) = pack_dir(dir.path()).unwrap();
    PackArchive::from_bytes(&bytes).unwrap()
}

#[nuclei::test]
async fn rollback_skips_collections_already_published_before_or_during_apply() {
    let (_dir, runtime, node, _access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());

    // Case 1: PreExisting is already live before apply_pack_graph_schemas runs.
    let pre_sdl = "type PreExisting { title: String }";
    let fresh1_sdl = "type FreshFirst { title: String }";
    node_access.add_collection(pre_sdl).await.unwrap();
    node_access
        .write(
            "test.seed_pre_existing",
            r#"mutation { create_PreExisting(input: { title: "stay" }) { _docID } }"#,
        )
        .await
        .unwrap();

    let pack_pre = build_pack_archive(
        "acme/pre",
        &[
            ("PreExisting".into(), pre_sdl.into()),
            ("FreshFirst".into(), fresh1_sdl.into()),
        ],
        &[],
        "pre-tools",
        "Pre",
    );
    let applied_pre = apply_pack_graph_schemas(
        &node_access,
        owner,
        &[PackSchemaInput::from_archive(&pack_pre).unwrap()],
    )
    .await
    .unwrap();
    assert_eq!(applied_pre.published_collections, vec!["FreshFirst"]);
    applied_pre.rollback(&node_access).await.unwrap();
    assert!(node.get_collection("FreshFirst").unwrap().is_none());
    assert!(node.get_collection("PreExisting").unwrap().is_some());
    let rows = node_access
        .execute("{ PreExisting { title } }")
        .await
        .unwrap();
    assert_eq!(rows["data"]["PreExisting"], json!([{"title": "stay"}]));

    // Case 2: RacedNote is missing during plan_pack_graph_schemas, then published
    // concurrently before apply_planned_pack_graph_schemas executes. Because
    // apply_schema_install returns receipt.requires_publication == false, rollback
    // must NOT drop RacedNote.
    let raced_sdl = "type RacedNote { title: String }";
    let fresh2_sdl = "type FreshSecond { title: String }";
    let pack_raced = build_pack_archive(
        "acme/raced",
        &[
            ("RacedNote".into(), raced_sdl.into()),
            ("FreshSecond".into(), fresh2_sdl.into()),
        ],
        &[],
        "raced-tools",
        "Raced",
    );
    let plan = plan_pack_graph_schemas(
        &node_access,
        owner,
        &[PackSchemaInput::from_archive(&pack_raced).unwrap()],
    )
    .await
    .unwrap();
    assert_eq!(plan.publications.len(), 2);

    // Concurrent installer publishes RacedNote and writes data between plan and apply.
    node_access.add_collection(raced_sdl).await.unwrap();
    node_access
        .write(
            "test.seed_raced_note",
            r#"mutation { create_RacedNote(input: { title: "concurrent" }) { _docID } }"#,
        )
        .await
        .unwrap();

    let applied_raced = apply_planned_pack_graph_schemas(&node_access, Some(owner), plan)
        .await
        .unwrap();
    assert_eq!(
        applied_raced.published_collections,
        vec!["FreshSecond"],
        "collections with receipt.requires_publication == false must not be marked for rollback"
    );
    applied_raced.rollback(&node_access).await.unwrap();
    assert!(node.get_collection("FreshSecond").unwrap().is_none());
    assert!(
        node.get_collection("RacedNote").unwrap().is_some(),
        "concurrently published collection must survive rollback"
    );
    let rows = node_access
        .execute("{ RacedNote { title } }")
        .await
        .unwrap();
    assert_eq!(rows["data"]["RacedNote"], json!([{"title": "concurrent"}]));

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn schema_patch_prevalidation_rejects_runtime_targets_and_malformed_json_before_publishing() {
    let (_dir, runtime, node, _access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());

    let dep = build_pack_archive(
        "acme/dep",
        &[("DepOwned".into(), "type DepOwned { label: String }".into())],
        &[],
        "dep-tools",
        "Dep",
    );
    let dep_input = PackSchemaInput::from_archive(&dep).unwrap();

    // 1. Direct patch targeting built-in runtime collection `Agent`.
    let root_runtime_patch = build_pack_archive_with_patches(
        "acme/root_runtime_patch",
        &[("RootNote".into(), "type RootNote { body: String }".into())],
        &[(
            "bad.patch.json".into(),
            json!([
                {"op": "add", "path": "/Agent/Fields/-", "value": {"Name": "extra", "Kind": "String"}}
            ])
            .to_string(),
        )],
        &["acme/dep".into()],
        "root-runtime-tools",
        "RootRuntime",
    );
    let err = apply_pack_graph_schemas(
        &node_access,
        owner,
        &[
            dep_input.clone(),
            PackSchemaInput::from_archive(&root_runtime_patch).unwrap(),
        ],
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            gents_protocol::error_chain::find_source::<CollectionOwnershipError>(err.as_ref()),
            Some(CollectionOwnershipError::RuntimeCollision { collection, .. }) if collection == "Agent"
        ),
        "expected RuntimeCollision for Agent, got: {err:#}"
    );
    assert!(
        node.get_collection("DepOwned").unwrap().is_none(),
        "dependency schema must not be published when root patch targets a runtime collection"
    );
    assert!(node.get_collection("RootNote").unwrap().is_none());

    // 2. Multi-op patch whose second op targets a built-in runtime collection.
    let root_multiop_patch = build_pack_archive_with_patches(
        "acme/root_multiop_patch",
        &[("RootNote".into(), "type RootNote { body: String }".into())],
        &[(
            "sneaky.patch.json".into(),
            json!([
                {"op": "add", "path": "/RootNote/Fields/-", "value": {"Name": "ok", "Kind": "String"}},
                {"op": "add", "path": "/Agent/Fields/-", "value": {"Name": "sneaky", "Kind": "String"}}
            ])
            .to_string(),
        )],
        &["acme/dep".into()],
        "root-multiop-tools",
        "RootMultiop",
    );
    let err = apply_pack_graph_schemas(
        &node_access,
        owner,
        &[
            dep_input.clone(),
            PackSchemaInput::from_archive(&root_multiop_patch).unwrap(),
        ],
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            gents_protocol::error_chain::find_source::<CollectionOwnershipError>(err.as_ref()),
            Some(CollectionOwnershipError::RuntimeCollision { collection, .. }) if collection == "Agent"
        ),
        "expected RuntimeCollision for Agent in multi-op patch, got: {err:#}"
    );
    assert!(node.get_collection("DepOwned").unwrap().is_none());
    assert!(node.get_collection("RootNote").unwrap().is_none());

    // 3. Malformed patch JSON must also fail pre-validation before publishing anything.
    let root_malformed_patch = build_pack_archive_with_patches(
        "acme/root_malformed_patch",
        &[("RootNote".into(), "type RootNote { body: String }".into())],
        &[("broken.patch.json".into(), "{ not valid json".into())],
        &["acme/dep".into()],
        "root-malformed-tools",
        "RootMalformed",
    );
    let err = apply_pack_graph_schemas(
        &node_access,
        owner,
        &[
            dep_input,
            PackSchemaInput::from_archive(&root_malformed_patch).unwrap(),
        ],
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("parsing schema patch JSON"),
        "expected malformed JSON error, got: {err:#}"
    );
    assert!(
        node.get_collection("DepOwned").unwrap().is_none(),
        "dependency schema must not be published when root patch JSON is malformed"
    );
    assert!(node.get_collection("RootNote").unwrap().is_none());

    node.shutdown().await.unwrap();
}

fn build_pack_archive_with_policies(
    coordinate: &str,
    collections: &[(String, String)],
    policy_files: &[(String, String)],
    dependencies: &[String],
    tools_id: &str,
    tools_display_name: &str,
) -> PackArchive {
    let (namespace, name) = crate::pack::registry::split_pack_coordinate(coordinate);
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("README.md"), "# Test Pack\n").unwrap();
    let mut assets = vec!["README.md".to_owned(), "pack_config.json".to_owned()];
    let mut schemas = Vec::new();
    if !collections.is_empty() {
        std::fs::create_dir_all(dir.path().join("schemas")).unwrap();
        for (index, (col_name, sdl)) in collections.iter().enumerate() {
            let rel = format!("schemas/col_{index}_{}.graphql", col_name.to_lowercase());
            std::fs::write(dir.path().join(&rel), sdl).unwrap();
            assets.push(rel.clone());
            schemas.push(rel);
        }
    }
    let mut policies = Vec::new();
    if !policy_files.is_empty() {
        std::fs::create_dir_all(dir.path().join("policies")).unwrap();
        for (file_name, body) in policy_files {
            let rel = format!("policies/{file_name}");
            std::fs::write(dir.path().join(&rel), body).unwrap();
            assets.push(rel.clone());
            policies.push(rel);
        }
    }
    let config = json!({
    "tools": [{
            "tools_id": tools_id,
            "node_did": "${GENTS_PACK_NODE_DID}",
            "display_name": tools_display_name,
        }]
    });
    std::fs::write(
        dir.path().join("pack_config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    let manifest = json!({
        "manifest_version": 1,
        "name": name,
        "namespace": namespace,
        "version": "1.0.0",
        "description": "Collection policy test pack",
        "authors": ["Test"],
        "assets": assets,
        "dependencies": dependencies,
        "config": "pack_config.json",
        "schemas": schemas,
        "policies": policies,
    });
    std::fs::write(
        dir.path().join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let (bytes, _) = pack_dir(dir.path()).unwrap();
    PackArchive::from_bytes(&bytes).unwrap()
}

#[nuclei::test]
async fn pack_declared_application_policy_enforces_acp_and_refuses_unsafe_bindings() {
    use crate::pack::collection_policy::CollectionPolicyError;
    use gents_store::config_client::NodePermission;

    let (_dir, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());

    let policy_json = json!({
        "name": "ScopedNotes",
        "resources": [{
            "name": "note",
            "relations": [{ "name": "reader", "types": ["actor"] }],
            "permissions": [
                { "name": "read", "relations": ["reader"] },
                { "name": "update", "relations": [] },
                { "name": "delete", "relations": [] }
            ]
        }]
    })
    .to_string();
    let protected_sdl =
        r#"type ProtectedNote @policy(id: "$ScopedNotes", resource: "note") { body: String }"#;

    let protected_pack = build_pack_archive_with_policies(
        "acme/protected_notes",
        &[("ProtectedNote".into(), protected_sdl.into())],
        &[("scoped_notes.json".into(), policy_json.clone())],
        &[],
        "protected-notes-tools",
        "ProtectedNotes",
    );

    install_archive_graph(&access, &node, &runtime, &protected_pack, &[])
        .await
        .unwrap();

    // Idempotent reinstall with the same declared policy and schema must succeed.
    install_archive_graph(&access, &node, &runtime, &protected_pack, &[])
        .await
        .unwrap();

    // Shared-collection co-ownership & preview_pack idempotency: a second pack
    // declaring the same policy and protected collection shares it cleanly and
    // schema preview reports no publication required.
    let sibling_protected_pack = build_pack_archive_with_policies(
        "beta/protected_notes_sibling",
        &[("ProtectedNote".into(), protected_sdl.into())],
        &[("scoped_notes.json".into(), policy_json.clone())],
        &[],
        "protected-notes-sibling-tools",
        "ProtectedNotesSibling",
    );
    let preview_plan = plan_pack_graph_schemas(
        &node_access,
        owner,
        &[PackSchemaInput::from_archive(&sibling_protected_pack).unwrap()],
    )
    .await
    .unwrap();
    assert!(
        preview_plan.publications.is_empty(),
        "preview of already-installed policy-protected collection must not republish"
    );
    assert_eq!(preview_plan.shared_collections, vec!["ProtectedNote"]);
    install_archive_graph(&access, &node, &runtime, &sibling_protected_pack, &[])
        .await
        .unwrap();

    let managed_agent = |nonce: &str| {
        let derived = gents_store::identity::derive_agent_identity(&runtime, nonce).unwrap();
        let resolved = gents_store::identity::resolve_agent_identity(
            &runtime,
            &gents_protocol::agent_identity::AgentIdentityBinding {
                agent_did: derived.did().to_owned(),
                creation_nonce: nonce.to_owned(),
            },
        )
        .unwrap();
        let did = identity::Did::new(resolved.did()).unwrap();
        let access =
            ConfigAccess::local_managed_agent(node.clone(), did.clone(), resolved.as_ref())
                .unwrap();
        (did, access)
    };

    // Verify real ACP enforcement on ProtectedNote:
    // 1. A non-admin managed Agent creates a ProtectedNote row.
    let (creator_did, creator_access) =
        managed_agent("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    for permission in [
        NodePermission::CollectionGet,
        NodePermission::DocumentRead,
        NodePermission::DocumentUpdate,
        NodePermission::DacRelationAdd,
        NodePermission::DacRelationDelete,
    ] {
        node_access
            .grant_node_permission(&creator_did, permission)
            .await
            .unwrap();
    }

    let created = creator_access
        .write(
            "test.pack_policy.create_note",
            r#"mutation { create_ProtectedNote(input: { body: "classified" }) { _docID } }"#,
        )
        .await
        .unwrap();
    let note_doc_id = gents_store::graphql::created_doc_id(&created, "ProtectedNote").unwrap();

    // 2. A managed Agent (even when granted NAC admin!) cannot read the row while ungranted
    //    because ConfigAccess::local_managed_agent enforces deny_dac_bypass.
    let (agent_did, agent_access) =
        managed_agent("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    node_access.grant_node_admin(&agent_did).await.unwrap();

    let denied_rows = agent_access
        .execute("{ ProtectedNote { _docID body } }")
        .await
        .unwrap();
    assert!(
        denied_rows["data"]["ProtectedNote"]
            .as_array()
            .unwrap()
            .is_empty(),
        "ungranted managed Agent must see zero rows on policy-protected pack collection"
    );

    // 3. Creator grants `reader` to the Agent -> now Agent reads the row.
    creator_access
        .transact_write("test.pack_policy.grant_reader", |txn| {
            let note_doc_id = &note_doc_id;
            let agent_did = &agent_did;
            Box::pin(async move {
                txn.add_actor_relationship("ProtectedNote", note_doc_id, "reader", agent_did)
                    .await
            })
        })
        .await
        .unwrap();
    let allowed_rows = agent_access
        .execute("{ ProtectedNote { _docID body } }")
        .await
        .unwrap();
    assert_eq!(
        allowed_rows["data"]["ProtectedNote"],
        json!([{"_docID": note_doc_id, "body": "classified"}])
    );

    // 4. Creator revokes `reader` -> Agent sees zero rows again.
    creator_access
        .transact_write("test.pack_policy.revoke_reader", |txn| {
            let note_doc_id = &note_doc_id;
            let agent_did = &agent_did;
            Box::pin(async move {
                txn.delete_actor_relationship("ProtectedNote", note_doc_id, "reader", agent_did)
                    .await
            })
        })
        .await
        .unwrap();
    let revoked_rows = agent_access
        .execute("{ ProtectedNote { _docID body } }")
        .await
        .unwrap();
    assert!(
        revoked_rows["data"]["ProtectedNote"]
            .as_array()
            .unwrap()
            .is_empty(),
        "revoked managed Agent must see zero rows again"
    );

    // 5. Refusals:
    // (a) Built-in runtime policy placeholder ($household) and literal built-in policy ID
    let builtin_pack = build_pack_archive_with_policies(
        "acme/bad_builtin",
        &[(
            "BadBuiltin".into(),
            r#"type BadBuiltin @policy(id: "$household", resource: "agents") { body: String }"#
                .into(),
        )],
        &[],
        &[],
        "bad-builtin-tools",
        "BadBuiltin",
    );
    let err = install_archive_graph(&access, &node, &runtime, &builtin_pack, &[])
        .await
        .unwrap_err();
    assert!(
        matches!(
            gents_protocol::error_chain::find_source::<CollectionPolicyError>(err.as_ref()),
            Some(CollectionPolicyError::BuiltInPolicyRef { collection, .. }) if collection == "BadBuiltin"
        ),
        "expected BuiltInPolicyRef, got: {err:#}"
    );
    assert!(node.get_collection("BadBuiltin").unwrap().is_none());

    let literal_builtin_id = gents_protocol::schemas::HomePolicyIds::node_store()
        .id(gents_protocol::schemas::BuiltInPolicy::Household);
    let literal_builtin_pack = build_pack_archive_with_policies(
        "acme/bad_literal_builtin",
        &[(
            "BadLiteralBuiltin".into(),
            format!(
                r#"type BadLiteralBuiltin @policy(id: "{literal_builtin_id}", resource: "agents") {{ body: String }}"#
            ),
        )],
        &[],
        &[],
        "bad-literal-builtin-tools",
        "BadLiteralBuiltin",
    );
    let err = install_archive_graph(&access, &node, &runtime, &literal_builtin_pack, &[])
        .await
        .unwrap_err();
    assert!(
        matches!(
            gents_protocol::error_chain::find_source::<CollectionPolicyError>(err.as_ref()),
            Some(CollectionPolicyError::BuiltInPolicyRef { collection, .. }) if collection == "BadLiteralBuiltin"
        ),
        "expected BuiltInPolicyRef for literal ID, got: {err:#}"
    );
    assert!(node.get_collection("BadLiteralBuiltin").unwrap().is_none());

    // (a2) Arbitrary concrete policy ID outside manifest.policies must be refused
    let concrete_pack = build_pack_archive_with_policies(
        "acme/bad_concrete",
        &[(
            "BadConcrete".into(),
            r#"type BadConcrete @policy(id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", resource: "note") { body: String }"#
                .into(),
        )],
        &[],
        &[],
        "bad-concrete-tools",
        "BadConcrete",
    );
    let err = install_archive_graph(&access, &node, &runtime, &concrete_pack, &[])
        .await
        .unwrap_err();
    assert!(
        matches!(
            gents_protocol::error_chain::find_source::<CollectionPolicyError>(err.as_ref()),
            Some(CollectionPolicyError::ConcretePolicyRef { collection, .. }) if collection == "BadConcrete"
        ),
        "expected ConcretePolicyRef, got: {err:#}"
    );
    assert!(node.get_collection("BadConcrete").unwrap().is_none());

    // (b) Undeclared $policy placeholder
    let undeclared_policy_pack = build_pack_archive_with_policies(
        "acme/bad_undeclared_policy",
        &[(
            "BadUndeclared".into(),
            r#"type BadUndeclared @policy(id: "$MissingPolicy", resource: "note") { body: String }"#.into(),
        )],
        &[],
        &[],
        "bad-undeclared-tools",
        "BadUndeclared",
    );
    let err = install_archive_graph(&access, &node, &runtime, &undeclared_policy_pack, &[])
        .await
        .unwrap_err();
    assert!(
        matches!(
            gents_protocol::error_chain::find_source::<CollectionPolicyError>(err.as_ref()),
            Some(CollectionPolicyError::UndeclaredPolicy { name, .. }) if name == "MissingPolicy"
        ),
        "expected UndeclaredPolicy, got: {err:#}"
    );
    assert!(node.get_collection("BadUndeclared").unwrap().is_none());

    // (c) Undeclared resource inside declared policy
    let undeclared_resource_pack = build_pack_archive_with_policies(
        "acme/bad_resource",
        &[(
            "BadResource".into(),
            r#"type BadResource @policy(id: "$ScopedNotes", resource: "secret") { body: String }"#
                .into(),
        )],
        &[("scoped_notes.json".into(), policy_json.clone())],
        &[],
        "bad-resource-tools",
        "BadResource",
    );
    let err = install_archive_graph(&access, &node, &runtime, &undeclared_resource_pack, &[])
        .await
        .unwrap_err();
    assert!(
        matches!(
            gents_protocol::error_chain::find_source::<CollectionPolicyError>(err.as_ref()),
            Some(CollectionPolicyError::UndeclaredResource { resource, .. }) if resource == "secret"
        ),
        "expected UndeclaredResource, got: {err:#}"
    );
    assert!(node.get_collection("BadResource").unwrap().is_none());

    // (d) Unprotected live collection cannot satisfy a policy-protected pack declaration.
    node.add_collection("type DriftNote { body: String }")
        .await
        .unwrap();
    let drift_pack = build_pack_archive_with_policies(
        "acme/drift_protected",
        &[(
            "DriftNote".into(),
            r#"type DriftNote @policy(id: "$ScopedNotes", resource: "note") { body: String }"#
                .into(),
        )],
        &[("scoped_notes.json".into(), policy_json)],
        &[],
        "drift-tools",
        "Drift",
    );
    let err = install_archive_graph(&access, &node, &runtime, &drift_pack, &[])
        .await
        .unwrap_err();
    assert!(
        matches!(
            gents_protocol::error_chain::find_source::<CollectionOwnershipError>(err.as_ref()),
            Some(CollectionOwnershipError::SchemaConflict { collection, .. }) if collection == "DriftNote"
        ),
        "expected SchemaConflict when live collection lacks declared @policy, got: {err:#}"
    );

    // (e) Directory-based `apply_pack_schemas_if_present` must preview before registering
    //     any new policy so a schema conflict leaves no orphan policy behind.
    let orphan_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(orphan_dir.path().join("schemas")).unwrap();
    std::fs::create_dir_all(orphan_dir.path().join("policies")).unwrap();
    let orphan_policy: gents_store::identity::ApplicationPolicy = serde_json::from_value(json!({
        "name": "OrphanCheckPolicy",
        "resources": [{
            "name": "note",
            "relations": [{ "name": "reader", "types": ["actor"] }],
            "permissions": [
                { "name": "read", "relations": ["reader"] },
                { "name": "update", "relations": [] },
                { "name": "delete", "relations": [] }
            ]
        }]
    }))
    .unwrap();
    let orphan_policy_id = node_access
        .predict_document_policy_id(&orphan_policy, Some(owner))
        .await
        .unwrap();
    std::fs::write(
        orphan_dir.path().join("policies/orphan.json"),
        serde_json::to_vec(&json!({
            "name": "OrphanCheckPolicy",
            "resources": [{
                "name": "note",
                "relations": [{ "name": "reader", "types": ["actor"] }],
                "permissions": [
                    { "name": "read", "relations": ["reader"] },
                    { "name": "update", "relations": [] },
                    { "name": "delete", "relations": [] }
                ]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        orphan_dir.path().join("schemas/drift.graphql"),
        r#"type DriftNote @policy(id: "$OrphanCheckPolicy", resource: "note") { body: String }"#,
    )
    .unwrap();
    assert!(
        crate::pack::collection_ownership::apply_pack_schemas_if_present(
            &node_access,
            orphan_dir.path(),
        )
        .await
        .is_err(),
        "conflicting schema must fail during preview"
    );
    assert!(
        !node_access
            .has_document_policy(&orphan_policy_id)
            .await
            .unwrap(),
        "failed schema preview must not leave an orphan policy registered"
    );

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn application_collection_users_requires_readable_archives_even_for_engineer_or_schema_free_flag(
) {
    let (_dir, runtime, node, _access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());
    let home = tempfile::tempdir().unwrap();

    node.add_collection("type ScratchItem { title: String }")
        .await
        .unwrap();

    let mut schema_free_files = std::collections::BTreeMap::from([
        (
            "manifest.json".to_owned(),
            serde_json::to_vec(&serde_json::json!({
                "manifest_version": 1,
                "name": "schema_free_helper",
                "namespace": "acme",
                "version": "1.0.0",
                "description": "A pack with a readable schema-free archive",
                "authors": ["tests"],
                "assets": ["README.md"],
            }))
            .unwrap(),
        ),
        ("README.md".to_owned(), b"# helper\n".to_vec()),
    ]);
    let mut schema_free_packed = Vec::new();
    let schema_free_header =
        crate::pack::archive::write_pack_files(&schema_free_files, &mut schema_free_packed)
            .unwrap();
    crate::pack::store::PackStore::new(home.path())
        .import(
            schema_free_packed.as_slice(),
            Some(&schema_free_header.digest),
        )
        .unwrap();
    crate::pack::write_home_install(
        home.path(),
        &crate::pack::HomePackInstall {
            coordinate: "acme/schema_free_helper".into(),
            version: "1.0.0".into(),
            digest: schema_free_header.digest,
            has_documents: false,
            assets: "packs/schema_free_helper".into(),
            plugins: vec![],
            dependency_assets: Vec::new(),
            installed_via: None,
            installed_at: "2026-01-01T00:00:00Z".into(),
            source: None,
            source_history: Vec::new(),
            created_collections: Vec::new(),
            pack_identity: Default::default(),
        },
    )
    .unwrap();
    let users =
        application_collection_users(&node_access, Some(home.path()), owner, "ScratchItem", None)
            .await
            .unwrap();
    assert!(
        users.is_empty(),
        "readable schema-free pack must not block removal of ScratchItem: {users:?}"
    );

    // Even when `has_documents == false`, an archive that ships SDL under schemas/ is checked.
    schema_free_files.insert(
        "manifest.json".to_owned(),
        serde_json::to_vec(&serde_json::json!({
            "manifest_version": 1,
            "name": "sneaky_sdl",
            "namespace": "acme",
            "version": "1.0.0",
            "description": "Schema-free config flag with SDL asset",
            "authors": ["tests"],
            "assets": ["README.md", "schemas/scratch.graphql"],
        }))
        .unwrap(),
    );
    schema_free_files.insert(
        "schemas/scratch.graphql".to_owned(),
        b"type ScratchItem { title: String }".to_vec(),
    );
    let mut sneaky_packed = Vec::new();
    let sneaky_header =
        crate::pack::archive::write_pack_files(&schema_free_files, &mut sneaky_packed).unwrap();
    crate::pack::store::PackStore::new(home.path())
        .import(sneaky_packed.as_slice(), Some(&sneaky_header.digest))
        .unwrap();
    crate::pack::write_home_install(
        home.path(),
        &crate::pack::HomePackInstall {
            coordinate: "acme/sneaky_sdl".into(),
            version: "1.0.0".into(),
            digest: sneaky_header.digest,
            has_documents: false,
            assets: "packs/sneaky_sdl".into(),
            plugins: vec![],
            dependency_assets: Vec::new(),
            installed_via: None,
            installed_at: "2026-01-01T00:00:00Z".into(),
            source: None,
            source_history: Vec::new(),
            created_collections: Vec::new(),
            pack_identity: Default::default(),
        },
    )
    .unwrap();

    // Missing archives fail closed even for gents/engineer or has_documents == false packs.
    node_access
        .write(
            "test.seed_engineer_install",
            &format!(
                r#"mutation {{ create_PackInstallation(input: {{ node_did: "{}", coordinate: "gents/engineer", version: "1.0.0", digest: "sha256:{}", explicit: true, plugin_store: false }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(owner),
                "a".repeat(64)
            ),
        )
        .await
        .unwrap();
    crate::pack::write_home_install(
        home.path(),
        &crate::pack::HomePackInstall {
            coordinate: "acme/missing_home_pack".into(),
            version: "1.0.0".into(),
            digest: format!("sha256:{}", "b".repeat(64)),
            has_documents: false,
            assets: "packs/missing_home_pack".into(),
            plugins: vec![],
            dependency_assets: Vec::new(),
            installed_via: None,
            installed_at: "2026-01-01T00:00:00Z".into(),
            source: None,
            source_history: Vec::new(),
            created_collections: Vec::new(),
            pack_identity: Default::default(),
        },
    )
    .unwrap();

    let users =
        application_collection_users(&node_access, Some(home.path()), owner, "ScratchItem", None)
            .await
            .unwrap();
    assert_eq!(users.len(), 3, "{users:?}");
    assert!(users
        .iter()
        .any(|u| u.user == "installed pack acme/sneaky_sdl declares it"));
    assert!(users.iter().any(|u| u
        .user
        .contains("installed pack gents/engineer: its declared collections cannot be read")));
    assert!(users.iter().any(|u| {
        u.user.contains(
            "installed pack acme/missing_home_pack: its declared collections cannot be read",
        )
    }));

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn in_graph_dependency_collection_is_not_published_or_introduced_by_dependent() {
    let (_dir, runtime, node, _access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());
    let sdl = sdl_for("DepItem", "v1");
    let dep = build_pack_archive(
        "acme/dep",
        &[("DepItem".to_owned(), sdl.clone())],
        &[],
        "dep-tools",
        "Dep Tools",
    );
    let root = build_pack_archive(
        "acme/root",
        &[("DepItem".to_owned(), sdl)],
        &[],
        "root-tools",
        "Root Tools",
    );
    let inputs = vec![
        PackSchemaInput::from_archive(&dep).unwrap(),
        PackSchemaInput::from_archive(&root).unwrap(),
    ];
    let plan = plan_pack_graph_schemas(&node_access, owner, &inputs)
        .await
        .unwrap();

    let dep_declared = &plan.declared_collections["acme/dep"];
    assert_eq!(dep_declared.len(), 1);
    assert!(dep_declared[0].published_by_this_pack);
    assert!(!dep_declared[0].already_live_before_install);
    assert!(!dep_declared[0].published_by_other_pack_in_same_graph);
    assert!(!plan.pack_collections["acme/dep"][0].introduced_by_pack);

    let root_declared = &plan.declared_collections["acme/root"];
    assert_eq!(root_declared.len(), 1);
    assert!(!root_declared[0].published_by_this_pack);
    assert!(!root_declared[0].already_live_before_install);
    assert!(root_declared[0].published_by_other_pack_in_same_graph);
    assert!(!plan.pack_collections["acme/root"][0].introduced_by_pack);

    let applied = apply_planned_pack_graph_schemas(&node_access, Some(owner), plan)
        .await
        .unwrap();
    assert!(applied.plan.pack_collections["acme/dep"][0].introduced_by_pack);
    assert!(!applied.plan.pack_collections["acme/root"][0].introduced_by_pack);

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn raced_schema_publication_clears_ownership_and_introduction_flags() {
    let (_dir, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());
    let sdl = sdl_for("RacedItem", "v1");
    let pack = build_pack_archive(
        "acme/racer",
        &[("RacedItem".to_owned(), sdl.clone())],
        &[],
        "racer-tools",
        "Racer Tools",
    );
    let inputs = vec![PackSchemaInput::from_archive(&pack).unwrap()];
    let plan = plan_pack_graph_schemas(&node_access, owner, &inputs)
        .await
        .unwrap();
    assert!(plan.declared_collections["acme/racer"][0].published_by_this_pack);
    assert!(!plan.pack_collections["acme/racer"][0].introduced_by_pack);

    let pre = gents_store::config_client::preview_schema_install(&node_access, &sdl)
        .await
        .unwrap();
    gents_store::config_client::apply_schema_install(&node_access, &sdl, &pre.artifact_digest)
        .await
        .unwrap();

    let applied = apply_planned_pack_graph_schemas(&node_access, Some(owner), plan)
        .await
        .unwrap();
    assert!(applied.published_collections.is_empty());
    assert!(applied.plan.created_collections.is_empty());
    assert!(applied
        .plan
        .shared_collections
        .contains(&"RacedItem".to_owned()));
    let declared = &applied.plan.declared_collections["acme/racer"][0];
    assert!(!declared.published_by_this_pack);
    assert!(declared.already_live_before_install);
    let recorded = &applied.plan.pack_collections["acme/racer"][0];
    assert!(!recorded.pack_owned);
    assert!(!recorded.introduced_by_pack);

    let pack_sdl = sdl_for("RacedPackOwned", "v1");
    let winner = build_pack_archive(
        "acme/winner",
        &[("RacedPackOwned".to_owned(), pack_sdl.clone())],
        &[],
        "winner-tools",
        "Winner Tools",
    );
    let loser = build_pack_archive(
        "acme/loser",
        &[("RacedPackOwned".to_owned(), pack_sdl)],
        &[],
        "loser-tools",
        "Loser Tools",
    );
    let loser_plan = plan_pack_graph_schemas(
        &node_access,
        owner,
        &[PackSchemaInput::from_archive(&loser).unwrap()],
    )
    .await
    .unwrap();
    install_archive_graph(&access, &node, &runtime, &winner, &[])
        .await
        .unwrap();
    let loser_applied = apply_planned_pack_graph_schemas(&node_access, Some(owner), loser_plan)
        .await
        .unwrap();
    let loser_recorded = &loser_applied.plan.pack_collections["acme/loser"][0];
    assert!(
        loser_recorded.pack_owned && !loser_recorded.introduced_by_pack,
        "racing against another pack's committed collection must preserve pack_owned without granting introduced_by_pack"
    );

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn share_owned_records_introduced_by_pack_false_while_creator_preserves_true() {
    let (_dir, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());
    let sdl = sdl_for("SharedNote", "v1");
    let creator = build_pack_archive(
        "acme/creator",
        &[("SharedNote".to_owned(), sdl.clone())],
        &[],
        "creator-tools",
        "Creator Tools",
    );
    install_archive_graph(&access, &node, &runtime, &creator, &[])
        .await
        .unwrap();
    let after_creator = list_pack_collection_records(&node_access, owner)
        .await
        .unwrap();
    assert!(after_creator["acme/creator"][0].pack_owned);
    assert!(after_creator["acme/creator"][0].introduced_by_pack);

    let codeclarer = build_pack_archive(
        "acme/codeclarer",
        &[("SharedNote".to_owned(), sdl.clone())],
        &[],
        "codeclarer-tools",
        "Codeclarer Tools",
    );
    install_archive_graph(&access, &node, &runtime, &codeclarer, &[])
        .await
        .unwrap();
    let after_both = list_pack_collection_records(&node_access, owner)
        .await
        .unwrap();
    assert!(after_both["acme/codeclarer"][0].pack_owned);
    assert!(!after_both["acme/codeclarer"][0].introduced_by_pack);

    let creator_upgrade = build_pack_archive(
        "acme/creator",
        &[("SharedNote".to_owned(), sdl)],
        &[],
        "creator-tools",
        "Creator Tools v2",
    );
    let upgrade_plan = plan_pack_graph_schemas(
        &node_access,
        owner,
        &[PackSchemaInput::from_archive(&creator_upgrade).unwrap()],
    )
    .await
    .unwrap();
    assert!(upgrade_plan.pack_collections["acme/creator"][0].introduced_by_pack);

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn rollback_preserves_concurrently_adopted_collection() {
    let (_dir, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());
    let shared_sdl = sdl_for("AdoptedCol", "v1");
    let solo_sdl = sdl_for("SoloCol", "v1");
    let pack_a = build_pack_archive(
        "acme/pack_a",
        &[
            ("AdoptedCol".to_owned(), shared_sdl.clone()),
            ("SoloCol".to_owned(), solo_sdl),
        ],
        &[],
        "a-tools",
        "Pack A Tools",
    );
    let applied_a = apply_pack_graph_schemas(
        &node_access,
        owner,
        &[PackSchemaInput::from_archive(&pack_a).unwrap()],
    )
    .await
    .unwrap();
    assert!(node_access
        .collection_version("AdoptedCol")
        .await
        .unwrap()
        .is_some());
    assert!(node_access
        .collection_version("SoloCol")
        .await
        .unwrap()
        .is_some());

    let pack_b = build_pack_archive(
        "acme/pack_b",
        &[("AdoptedCol".to_owned(), shared_sdl)],
        &[],
        "b-tools",
        "Pack B Tools",
    );
    install_archive_graph(&access, &node, &runtime, &pack_b, &[])
        .await
        .unwrap();

    applied_a.rollback(&node_access).await.unwrap();
    assert!(
        node_access
            .collection_version("AdoptedCol")
            .await
            .unwrap()
            .is_some(),
        "rollback must preserve collections adopted by another committed PackInstallation"
    );
    assert!(
        node_access
            .collection_version("SoloCol")
            .await
            .unwrap()
            .is_none(),
        "rollback must still remove unreferenced newly published collections"
    );

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn creator_upgrade_with_codeclaring_dependency_preserves_introduced_by_pack() {
    let (_dir, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = runtime.did();
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());
    let sdl = sdl_for("CreatorCol", "v1");
    let creator_v1 = build_pack_archive(
        "acme/creator",
        &[("CreatorCol".to_owned(), sdl.clone())],
        &[],
        "creator-tools",
        "Creator Tools",
    );
    install_archive_graph(&access, &node, &runtime, &creator_v1, &[])
        .await
        .unwrap();

    let dep = build_pack_archive(
        "acme/dep",
        &[("CreatorCol".to_owned(), sdl.clone())],
        &[],
        "dep-tools",
        "Dep Tools",
    );
    let creator_v2 = build_pack_archive(
        "acme/creator",
        &[("CreatorCol".to_owned(), sdl)],
        &[],
        "creator-tools",
        "Creator Tools v2",
    );
    let plan = plan_pack_graph_schemas(
        &node_access,
        owner,
        &[
            PackSchemaInput::from_archive(&dep).unwrap(),
            PackSchemaInput::from_archive(&creator_v2).unwrap(),
        ],
    )
    .await
    .unwrap();
    assert!(
        plan.pack_collections["acme/creator"][0].introduced_by_pack,
        "historical creation provenance must be preserved when a dependency co-declares"
    );
    assert!(
        !plan.pack_collections["acme/dep"][0].introduced_by_pack,
        "co-declaring dependency must not receive creation provenance"
    );
    assert!(
        plan.declared_collections["acme/creator"][0].published_by_other_pack_in_same_graph,
        "co-declaration in same graph still gates write widening while dependency co-declares"
    );

    node.shutdown().await.unwrap();
}

async fn replicating_store(name: &str) -> gents_store::test_support::TestStore {
    use gents_store::test_support::transport::{test_p2p_config, TestP2pAdmission};

    let store = gents_store::test_support::TestStore::start_configured(
        name,
        gents_store::node_extension::Extensions::none(),
        std::sync::Arc::new(|home, builder| {
            builder.with_pinc(test_p2p_config(&TestP2pAdmission::default(), home))
        }),
    )
    .await;
    store
        .node
        .add_collection("type ReplicatedScratch { title: String }")
        .await
        .unwrap();
    store
}

#[nuclei::test]
async fn application_collection_users_names_the_peer_a_live_replicator_carries_it_to() {
    let home = replicating_store("collection-users-replicating-home").await;
    let peer = replicating_store("collection-users-replicating-peer").await;
    let owner = home.node.node_identity_did().unwrap().to_owned();
    let access = ConfigAccess::local_as(home.node.clone(), identity::Did::new(&owner).unwrap());
    let unused = application_collection_users(&access, None, &owner, "ReplicatedScratch", None)
        .await
        .unwrap();
    assert!(unused.is_empty(), "{unused:?}");

    let peer_address = gents_store::test_support::transport::wait_for_listen_addr(&peer.node).await;
    gents_store::node_access::operations(&home.node)
        .unwrap()
        .add_replicator(
            vec!["ReplicatedScratch".into()],
            Some(&peer_address),
            Default::default(),
            Vec::new(),
            None,
        )
        .await
        .unwrap();

    let users = application_collection_users(&access, None, &owner, "ReplicatedScratch", None)
        .await
        .unwrap();
    assert_eq!(users.len(), 1, "{users:?}");
    assert!(
        users[0].user.starts_with("replication to peer"),
        "{users:?}"
    );
    assert!(
        users[0]
            .release_with
            .contains(r#"{"collections":["ReplicatedScratch"]}"#),
        "{users:?}"
    );

    home.node.shutdown().await.unwrap();
    peer.node.shutdown().await.unwrap();
}
