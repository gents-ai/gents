use super::*;
use gents_protocol::job::{PluginDataDeclaration, PluginJobDeclaration, StampedField};

#[test]
fn a_run_script_import_needs_a_job_plugin_with_a_script_input() {
    let ok = PackPlugin {
        job: PluginJobDeclaration(true),
        host_imports: vec![HostImport::RunScript],
        input_schema: serde_json::json!({"type": "object", "properties": {"script": {"type": "string"}}}),
        ..valid_plugin()
    };
    ok.validate().unwrap();
    let no_job = PackPlugin {
        job: PluginJobDeclaration(false),
        ..ok.clone()
    };
    assert!(no_job
        .validate()
        .unwrap_err()
        .to_string()
        .contains("host_imports"));
    let no_script = PackPlugin {
        input_schema: serde_json::json!({"type": "object", "properties": {}}),
        ..ok.clone()
    };
    assert!(no_script
        .validate()
        .unwrap_err()
        .to_string()
        .contains("script"));
}

#[test]
fn host_imports_round_trip_and_default_empty() {
    let text = r#"{"name":"w","description":"d","artifact":"a.afb","language":"rust","input_schema":{},"job":true,"host_imports":["run_script"]}"#;
    let plugin: PackPlugin = serde_json::from_str(text).unwrap();
    assert_eq!(plugin.host_imports, vec![HostImport::RunScript]);
    assert!(serde_json::to_value(PackPlugin::default())
        .unwrap()
        .get("host_imports")
        .is_none());
}

#[test]
fn host_calls_are_an_ordinary_plugin_seam() {
    let mut plugin = valid_plugin();
    plugin.host_imports = vec![HostImport::HostCall];
    plugin.validate().unwrap();
    plugin.job = PluginJobDeclaration(true);
    assert!(plugin.validate().is_err());
}

fn valid_plugin() -> PackPlugin {
    PackPlugin {
        name: "format_check".to_owned(),
        description: "Checks formatting".to_owned(),
        artifact: "plugins/format_check.afb".to_owned(),
        source: None,
        language: "rust".to_owned(),
        input_schema: serde_json::json!({"type": "object"}),
        manifold: None,
        instructions: None,
        bind_dir: None,
        limits: None,
        model_slot: None,
        service: None,
        ..Default::default()
    }
}

#[test]
fn plugin_manifest_job_fields_parse_from_the_job_fixture() {
    let manifest: serde_json::Value = serde_json::from_str(include_str!(
        "../../../gents/tests/fixtures/packs/job_plugin_fixture/manifest.json"
    ))
    .unwrap();
    let plugin: PackPlugin = serde_json::from_value(manifest["plugins"][0].clone()).unwrap();
    assert_eq!(plugin.job, PluginJobDeclaration(true));
    let data = plugin.data.expect("the fixture declares data");
    assert_eq!(data.collections, ["FixtureNote"]);
    assert_eq!(data.ops, ["query", "insert"]);
    assert_eq!(
        data.stamped.get("job_row_doc_id"),
        Some(&StampedField::JobRowDocId)
    );
    assert_eq!(
        data.stamped.get("chain_root_doc_id"),
        Some(&StampedField::ChainRootDocId)
    );
}

#[test]
fn plugin_manifest_job_fields_default_off_and_are_not_serialized() {
    let plain = serde_json::json!({
        "name": "format_check",
        "description": "Checks formatting",
        "artifact": "plugins/format_check.afb",
        "language": "rust",
        "input_schema": {"type": "object"}
    });
    let plugin: PackPlugin = serde_json::from_value(plain.clone()).unwrap();
    assert_eq!(plugin.job, PluginJobDeclaration(false));
    assert!(plugin.data.is_none());
    assert_eq!(serde_json::to_value(&plugin).unwrap(), plain);
}

fn data_plugin(collections: &[&str], ops: &[&str]) -> PackPlugin {
    PackPlugin {
        data: Some(PluginDataDeclaration {
            collections: collections.iter().map(|name| (*name).to_owned()).collect(),
            ops: ops.iter().map(|name| (*name).to_owned()).collect(),
            stamped: BTreeMap::new(),
        }),
        ..valid_plugin()
    }
}

fn refusal(plugin: &PackPlugin) -> String {
    format!("{:#}", plugin.validate().expect_err("must be refused"))
}

#[test]
fn data_collections_must_be_non_empty_and_unique() {
    data_plugin(&["FixtureNote"], &["query"])
        .validate()
        .unwrap();
    for collections in [&[][..], &["FixtureNote", "FixtureNote"][..]] {
        let message = refusal(&data_plugin(collections, &["query"]));
        assert!(message.contains("format_check"), "{message}");
        assert!(message.contains("data.collections"), "{message}");
    }
}

#[test]
fn unknown_data_ops_are_refused() {
    data_plugin(&["FixtureNote"], &["query", "insert", "update", "delete"])
        .validate()
        .unwrap();
    let message = refusal(&data_plugin(&["FixtureNote"], &["query", "upsert"]));
    assert!(message.contains("format_check"), "{message}");
    assert!(message.contains("data.ops"), "{message}");
    assert!(message.contains("upsert"), "{message}");
}

#[test]
fn unknown_stamp_values_are_refused() {
    let plugin = |stamp: &str| {
        serde_json::from_value::<PackPlugin>(serde_json::json!({
            "name": "format_check",
            "description": "Checks formatting",
            "artifact": "plugins/format_check.afb",
            "language": "rust",
            "input_schema": {"type": "object"},
            "data": {
                "collections": ["FixtureNote"],
                "ops": ["insert"],
                "stamped": {"owner": stamp}
            }
        }))
    };
    plugin("caller_did").unwrap().validate().unwrap();
    let error = plugin("host_secret").expect_err("an unknown stamp value must not parse");
    assert!(error.to_string().contains("host_secret"), "{error}");
}

#[test]
fn stamped_keys_must_be_graphql_names() {
    let mut plugin = data_plugin(&["FixtureNote"], &["insert"]);
    let data = plugin.data.as_mut().unwrap();
    data.stamped
        .insert("owner_did".to_owned(), StampedField::CallerDid);
    plugin.validate().unwrap();
    let data = plugin.data.as_mut().unwrap();
    data.stamped
        .insert("owner did {".to_owned(), StampedField::SessionId);
    let message = refusal(&plugin);
    assert!(message.contains("format_check"), "{message}");
    assert!(message.contains("data.stamped"), "{message}");
    assert!(message.contains("owner did {"), "{message}");
}

#[test]
fn secret_stamped_field_names_are_refused() {
    for field in ["api_token", "clientSecret", "password_hash", "signing_key"] {
        let mut plugin = data_plugin(&["FixtureNote"], &["insert"]);
        plugin
            .data
            .as_mut()
            .unwrap()
            .stamped
            .insert(field.to_owned(), StampedField::CallerDid);
        let message = refusal(&plugin);
        assert!(message.contains("format_check"), "{message}");
        assert!(message.contains(field), "{message}");
    }
}

fn plugins_pack(slots: serde_json::Value, model_slot: Option<&str>) -> PackManifest {
    let mut plugin = serde_json::to_value(valid_plugin()).unwrap();
    plugin["model_slot"] = serde_json::json!(model_slot);
    serde_json::from_value(serde_json::json!({
        "manifest_version": 1, "name": "ocr", "version": "1.0.0",
        "description": "reads pages", "authors": ["tests"],
        "assets": ["README.md", "plugins/format_check.afb"],
        "inference_slots": slots, "plugins": [plugin],
    }))
    .unwrap()
}

#[test]
fn plugin_model_slots_follow_the_lean_model() {
    gents_lean_vocab::families::tool_policy_plugin_model_slot_allowed::replay(|i| {
        let slots = if i.declared {
            serde_json::json!([{"name":"remote_ocr", "description":"d",
                "optional":i.optional,
                "agents":if i.agent_free {vec![]} else {vec!["scan"]}}])
        } else {
            serde_json::json!([])
        };
        let mut manifest = plugins_pack(slots, Some("remote_ocr"));
        manifest.config = Some("config.json".to_owned());
        manifest.metadata.assets.push("config.json".to_owned());
        validate_pack_manifest(&manifest).is_ok()
    });
}

#[test]
fn documents_pack_dependencies_validate() {
    let manifest = documents_manifest(vec!["acme/helper", "acme/other"]);
    validate_pack_manifest(&manifest).unwrap();
}

fn documents_manifest(dependencies: Vec<&str>) -> PackManifest {
    serde_json::from_value(serde_json::json!({
        "manifest_version": 1,
        "name": "dep_test",
        "version": "1.0.0",
        "description": "a test documents pack",
        "authors": ["gents"],
        "assets": ["README.md", "pack_config.json"],
        "config": "pack_config.json",
        "dependencies": dependencies,
    }))
    .unwrap()
}

#[test]
fn sibling_actor_calls_require_accepting_actor_in_same_pack() {
    let manifest_with = |accept_calls: bool, target: &str| -> PackManifest {
        serde_json::from_value(serde_json::json!({
            "manifest_version": 1,
            "name": "raft",
            "version": "0.1.0",
            "description": "raft pack",
            "authors": ["gents"],
            "assets": ["README.md", "plugins/raft.afb", "plugins/raft_actor.afb"],
            "plugins": [
                {
                    "name": "raft",
                    "description": "foreground cli",
                    "artifact": "plugins/raft.afb",
                    "language": "rust",
                    "input_schema": {"type": "object"},
                    "actor_calls": [target]
                },
                {
                    "name": "raft_actor",
                    "description": "background actor",
                    "artifact": "plugins/raft_actor.afb",
                    "language": "rust",
                    "input_schema": {"type": "object"},
                    "host_imports": ["host_call"],
                    "actor": {
                        "local_kv": true,
                        "accept_calls": accept_calls
                    }
                }
            ]
        }))
        .unwrap()
    };

    validate_pack_manifest(&manifest_with(true, "raft_actor")).expect("valid sibling actor call");
    assert!(validate_pack_manifest(&manifest_with(false, "raft_actor")).is_err());
    assert!(validate_pack_manifest(&manifest_with(true, "other_actor")).is_err());
}
