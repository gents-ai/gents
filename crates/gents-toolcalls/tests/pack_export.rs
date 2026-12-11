use std::collections::BTreeMap;

use serde_json::{json, Value};

use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_pack::pack::archive::{pack_dir, PackArchive};
use gents_pack::pack::authoring::export::{export_pack, ExportSelection};
use gents_pack::pack::{
    install_prepared_document_pack_with_options, prepare_document_pack_archive_with_runtime,
    DocumentPackInstallOptions, DriftPolicy, InstallReport, InstalledVia,
};
use gents_store::config_client::ConfigAccess;
use gents_store::{collection::Collection, identity::NodeIdentity as _};

async fn apply(access: &ConfigAccess, documents: Vec<(Collection, Value)>) {
    let plan = DesiredStateApplyPlan::new(
        documents
            .into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
    )
    .unwrap();
    access
        .transact_write("test.pack_export.apply", |txn| {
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

async fn install_in(
    db: &gents_store::test_support::TestStore,
    user: &gents_store::identity::KeyIdentity,
    access: &ConfigAccess,
    archive: &PackArchive,
    bindings: &BTreeMap<String, String>,
    plugin_home: Option<&std::path::Path>,
    variables: &BTreeMap<String, String>,
) -> anyhow::Result<InstallReport> {
    let runtime = db.node_identity.clone();
    let local = ConfigAccess::local_as(db.node.clone(), identity::Did::new(user.did()).unwrap());
    let prepared = prepare_document_pack_archive_with_runtime(
        &gents_pack::pack::InstallTarget {
            access: &local,
            owner: runtime.did(),
            plugin_home: plugin_home
                .map(|home| gents_pack::plugin::store::StoreWriter::Offline(home.to_owned()))
                .as_ref(),
        },
        archive,
        &gents_pack::pack::PackGraphInputs {
            dependencies: &[],
            requested: bindings,
            environment: &|name| variables.get(name).cloned(),
            overrides: &Default::default(),
        },
        runtime.as_ref(),
    )
    .await?;
    install_prepared_document_pack_with_options(
        &gents_pack::pack::InstallTarget {
            access,
            owner: runtime.did(),
            plugin_home: plugin_home
                .map(|home| gents_pack::plugin::store::StoreWriter::Offline(home.to_owned()))
                .as_ref(),
        },
        archive,
        &[],
        &prepared,
        DocumentPackInstallOptions {
            grant_authority: false,
            installed_via: InstalledVia::Operator,
            policy: gents_pack::pack::DocumentGraphPolicy {
                drift: DriftPolicy::Refuse,
                profiles: &gents_inference::resolved::ProviderProfilePolicy,
            },
            guard: None,
            held: Some(runtime.as_ref()),
        },
    )
    .await
}

async fn rows(access: &ConfigAccess, query: &str) -> Value {
    access.execute(query).await.unwrap()["data"].clone()
}

#[nuclei::test]
async fn a_plugin_built_on_the_node_exports_as_the_packs_plugin_and_runs_where_it_installs() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "pack-export-plugin",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let worker = gents_inference::test_support::default_agent(&signed_home).await;
    let (origin, _user, access) = signed_home.into_parts();
    let owner = origin.node_identity.did().to_owned();
    let tools_id = format!("{}:tools", worker.agent_did);
    let source = "module.exports = (input) => ({ n: input.n * 2 });\n";
    apply(
        &access,
        vec![
            (
                Collection::Tools,
                json!({"node_did":owner,"tools_id":tools_id,"integrations":{"plugins":[
                    {"plugin":"node/double","digest":"sha256:0000000000000000000000000000000000000000000000000000000000000000"}
                ]}}),
            ),
            (
                Collection::AgentContext,
                json!({"node_did":owner,"context_id":format!("{}:context", worker.agent_did),"tools_id":tools_id,"system_prompt":"You double numbers.\n"}),
            ),
        ],
    )
    .await;
    let ws_doc_id = access
        .transact_write("test.pack_export.seed_source", |txn| {
            let owner = owner.clone();
            Box::pin(async move {
                let node_doc = gents_documents::configuration_node_doc(txn, &owner, None).await?;
                let spec = json!({
                    "language": "js",
                    "description": "Doubles n.",
                    "input_schema": {"type": "object", "properties": {"n": {"type": "number"}}}
                });
                let ws_doc_id = gents_documents::source_workspace::create_workspace(
                    txn,
                    &node_doc,
                    &gents_documents::source_workspace::NewWorkspace {
                        node_did: &owner,
                        workspace_id: "double",
                        kind: gents_documents::source_workspace::SourceKind::Plugin,
                        display_name: None,
                        description: None,
                        spec: &spec,
                        tags: &[],
                    },
                    chrono::Utc::now(),
                )
                .await?;
                Ok::<_, anyhow::Error>(ws_doc_id)
            })
        })
        .await
        .unwrap();
    access
        .transact_write("test.pack_export.seed_source_files", |txn| {
            let ws_doc_id = ws_doc_id.clone();
            Box::pin(async move {
                let now = chrono::Utc::now();
                gents_documents::source_workspace::put_file(
                    txn,
                    &ws_doc_id,
                    "src/main.js",
                    gents_documents::source_workspace::FileContent::Text(source),
                    now,
                )
                .await?;
                let case_text = json!({"input":{"n":2},"expect":{"n":4}}).to_string();
                gents_documents::source_workspace::put_file(
                    txn,
                    &ws_doc_id,
                    "tests/two.json",
                    gents_documents::source_workspace::FileContent::Text(&case_text),
                    now,
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    let out = tempfile::tempdir().unwrap();
    let selection = |documents: Vec<(Collection, String)>| ExportSelection {
        documents: documents.into_iter().collect(),
        ..ExportSelection::default()
    };
    let missing_receipt = export_pack(
        &access,
        &owner,
        &out.path().join("doubler-no-receipt"),
        "doubler",
        "fixture",
        None,
        &selection(vec![(Collection::Agent, worker.agent_did.clone())]),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{missing_receipt:#}").contains("has no installed build receipt for node/double"),
        "{missing_receipt:#}"
    );

    let node_access = ConfigAccess::local_as(
        origin.node.clone(),
        identity::Did::new(origin.node_identity.did()).unwrap(),
    );
    let seed_install_receipt = |sequence: u64, source_digest: String| {
        let node_access = node_access.clone();
        let owner = owner.clone();
        let ws_doc_id = ws_doc_id.clone();
        async move {
            node_access
                .transact_write("test.pack_export.seed_install_receipt", |txn| {
                    let owner = owner.clone();
                    let ws_doc_id = ws_doc_id.clone();
                    let source_digest = source_digest.clone();
                    Box::pin(async move {
                        let node_doc =
                            gents_documents::configuration_node_doc(txn, &owner, None).await?;
                        let receipt = gents_documents::source_workspace::SourceReceiptDocument {
                            node_doc_id: node_doc,
                            workspace_doc_id: ws_doc_id,
                            receipt_id: format!("install-{sequence}"),
                            attempt_id: format!("attempt-{sequence}"),
                            sequence,
                            phase: "install".into(),
                            kind: gents_documents::source_workspace::SourceKind::Plugin,
                            source_digest,
                            inputs: Value::Null,
                            toolchain: Value::Null,
                            outcome: "installed".into(),
                            cases: Value::Null,
                            checks: Value::Null,
                            archive_digest: None,
                            artifact_digest: None,
                            artifact_bytes: None,
                            build_receipt_id: None,
                            installed_ref: Some("node/double".into()),
                            requester_did: owner,
                            caused_by_request_doc_id: None,
                            caused_by_tool_call_doc_id: None,
                            created_at: chrono::Utc::now().to_rfc3339(),
                        };
                        gents_documents::source_workspace::create_receipt(txn, &receipt).await?;
                        Ok::<_, anyhow::Error>(())
                    })
                })
                .await
                .unwrap();
        }
    };

    seed_install_receipt(1, "sha256:stale".into()).await;
    let drifted = export_pack(
        &access,
        &owner,
        &out.path().join("doubler-drifted"),
        "doubler",
        "fixture",
        None,
        &selection(vec![(Collection::Agent, worker.agent_did.clone())]),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{drifted:#}").contains("changed after the installed build of node/double"),
        "{drifted:#}"
    );

    let current_digest = access
        .transact_readonly("test.pack_export.tree_digest", |txn| {
            let ws_doc_id = ws_doc_id.clone();
            Box::pin(async move {
                let tree = gents_documents::source_workspace::read_tree(txn, &ws_doc_id)
                    .await?
                    .expect("seeded workspace");
                Ok::<_, anyhow::Error>(tree.digest().expect("canonical source digest"))
            })
        })
        .await
        .unwrap();
    seed_install_receipt(2, current_digest).await;

    let report = export_pack(
        &access,
        &owner,
        &out.path().join("doubler"),
        "doubler",
        "fixture",
        None,
        &selection(vec![(Collection::Agent, worker.agent_did.clone())]),
    )
    .await
    .unwrap();
    assert_eq!(report.plugins, ["fixture/double"]);
    assert!(
        report.by_reference.iter().any(|pulled| {
            pulled.part == "SourceWorkspace/double"
                && pulled.via == format!("Tools/{tools_id} integrations.plugins")
        }),
        "{:?}",
        report.by_reference
    );
    assert_eq!(report.check.unbuilt, ["double"], "{:?}", report.check);
    let config: Value = serde_json::from_str(
        &std::fs::read_to_string(report.dir.join("pack_config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        config["tools"][0]["integrations"]["plugins"],
        json!([{"plugin": "fixture/double"}]),
        "the Tools select the pack's plugin, unpinned: {config}"
    );
    let manifest = gents_pack::pack::authoring::read_manifest(&report.dir).unwrap();
    let plugin = &manifest.metadata.plugins[0];
    assert_eq!(
        (plugin.name.as_str(), plugin.language.as_str()),
        ("double", "js")
    );
    assert_eq!(plugin.description, "Doubles n.");
    assert_eq!(plugin.input_schema["properties"]["n"]["type"], "number");
    assert_eq!(
        gents_pack::pack::authoring::plugins_with_source(&manifest),
        ["double"]
    );
    assert_eq!(
        std::fs::read_to_string(report.dir.join("plugins/double/source/main.js")).unwrap(),
        source
    );
    let case: Value = serde_json::from_str(
        &std::fs::read_to_string(report.dir.join("plugins/double/tests/two.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(case, json!({"input":{"n":2},"expect":{"n":4}}));

    // `pack build` compiles the source; a prebuilt artifact stands in for it.
    std::fs::write(
        report.dir.join(&plugin.artifact),
        gents_pack::plugin::test_fixtures::build_plugin_afb(
            &gents_pack::plugin::test_fixtures::constant_output_wat(br#"{"n":4}"#),
        ),
    )
    .unwrap();
    let check = gents_pack::pack::authoring::check_dir(&report.dir).await;
    assert!(
        check.problems.is_empty() && check.unbuilt.is_empty(),
        "{check:#?}"
    );
    let (bytes, _) = pack_dir(&report.dir).unwrap();
    let archive = PackArchive::from_bytes(&bytes).unwrap();

    let (second, second_user, second_access) = gents_documents::test_support::SignedHome::start(
        "pack-export-plugin-second",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await
    .into_parts();
    let second_owner = second.node_identity.did().to_owned();
    apply(
        &second_access,
        vec![
            (
                Collection::InferenceBackend,
                json!({"node_did":second_owner,"backend_id":"backend","name":"Test","provider_kind":"OpenAiCompatible","endpoint":"http://127.0.0.1:1/v1","auth":{"kind":"unauthenticated"}}),
            ),
            (
                Collection::InferenceProfile,
                json!({"node_did":second_owner,"profile_id":"profile","backend_id":"backend","model_name":"test-model"}),
            ),
        ],
    )
    .await;
    let home = tempfile::tempdir().unwrap();
    let slot = report.inference_slots[0]["name"].as_str().unwrap();
    install_in(
        &second,
        &second_user,
        &second_access,
        &archive,
        &BTreeMap::from([(slot.to_owned(), "profile".to_owned())]),
        Some(home.path()),
        &BTreeMap::new(),
    )
    .await
    .unwrap();
    let live = rows(&second_access, "{ Tools { integrations } }").await;
    assert_eq!(
        live["Tools"][0]["integrations"]["plugins"][0]["plugin"], "fixture/double",
        "{live}"
    );
    let executor = gents_plugin_exec::executor::PluginExecutor::new(Some(home.path().to_owned()));
    let installed = executor.resolve("fixture/double", None).unwrap();
    let call = executor
        .call(
            &installed,
            json!({"n": 2}),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    assert_eq!(call.coordinate, "fixture/double");
    assert!(
        format!("{:?}", call.outcome).contains("4"),
        "{:?}",
        call.outcome
    );

    // A selection with no source on the node, and one another pack ships,
    // are each refused by name.
    apply(
        &access,
        vec![(
            Collection::Tools,
            json!({"node_did":owner,"tools_id":tools_id,"integrations":{"plugins":[
                {"plugin":"node/absent"},{"plugin":"gents/web_search"}
            ]}}),
        )],
    )
    .await;
    let refused = export_pack(
        &access,
        &owner,
        &out.path().join("refused"),
        "refused",
        "fixture",
        None,
        &selection(vec![(Collection::Tools, tools_id.clone())]),
    )
    .await
    .unwrap_err();
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("selects plugin node/absent, and SourceWorkspace/absent"),
        "{refused}"
    );
    assert!(
        refused.contains("selects plugin gents/web_search, which an installed pack ships"),
        "{refused}"
    );
}
