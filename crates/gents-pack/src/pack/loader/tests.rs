use super::*;
use serde_json::json;

fn manifest() -> PackManifest {
    serde_json::from_value(json!({
        "manifest_version":1,"name":"example","version":"1","description":"Example",
        "authors":["Example"],
        "assets":["README.md","config/bundle.json","config/prompt.md"],
        "config":"config/bundle.json",
    }))
    .unwrap()
}

fn load(value: Value) -> Result<PackConfig> {
    load_pack_config(
        &manifest(),
        &PackInstallOptions {
            node_did: "did:key:owner".into(),
        },
        &|path| match path {
            "config/bundle.json" => Ok(serde_json::to_vec(&value)?),
            "config/prompt.md" => Ok(b"literal {{ task.input }} ${HOST_SHELL}".to_vec()),
            _ => anyhow::bail!("unexpected asset {path}"),
        },
        &|name| (name == "TEXT").then(|| "quoted \"value\"\nsecond line".into()),
    )
}

#[test]
fn document_loading_applies_scope_defaults_and_literal_sidecars() {
    let value = json!({
        "contexts":[{"context_id":"work","system_prompt":"./prompt.md"}],
        "tasks":[{"task_id":"review","agent_did":"reviewer","prompt_template":"./prompt.md"}],
        "agent_targets":[{"target_id":"remote","name":"remote","target_node_did":"did:key:foreign","agent_did":"worker"}],
        "tools":null
    });
    let document = load(value).unwrap();
    assert_eq!(document.agent_targets[0].node_did, "did:key:owner");
    assert_eq!(document.agent_targets[0].target_node_did, "did:key:foreign");
    assert_eq!(document.tasks[0].node_did, "did:key:owner");
    assert!(document.tasks[0].enabled);
    assert!(document.tools.is_empty());
    assert_eq!(
        document.contexts[0].system_prompt.as_deref(),
        Some("literal {{ task.input }} ${HOST_SHELL}")
    );
    assert_eq!(
        document.tasks[0].prompt_template,
        "literal {{ task.input }} ${HOST_SHELL}"
    );
}

#[test]
fn interpolation_cannot_change_json_structure_and_preserves_task_braces() {
    let config = load(json!({"tasks":[{
        "task_id":"review","agent_did":"reviewer",
        "prompt_template":"${TEXT} {{ task.input }} $${LITERAL} ${MISSING:-fallback}"
    }]}))
    .unwrap();
    assert_eq!(
        config.tasks[0].prompt_template,
        "quoted \"value\"\nsecond line {{ task.input }} ${LITERAL} fallback"
    );
    assert!(load(json!({"contexts":[{"context_id":"work","display_name":"${UNSET}"}]})).is_err());
}

fn load_with(
    environment: &'static dyn Fn(&str) -> Option<String>,
    value: Value,
) -> Result<PackConfig> {
    load_pack_config(
        &manifest(),
        &PackInstallOptions {
            node_did: "did:key:owner".into(),
        },
        &|path| match path {
            "config/bundle.json" => Ok(serde_json::to_vec(&value)?),
            _ => anyhow::bail!("unexpected asset {path}"),
        },
        environment,
    )
}

#[test]
fn a_typed_field_reads_a_substitution_as_its_scalar_and_refuses_other_text() {
    let threshold =
        |value: Value| json!({"compactions":[{"compaction_id":"compaction","threshold":value}]});
    let load_nothing = |value: Value| load_with(&|_| None, value);
    let defaulted = load_nothing(threshold(json!("${T:-0.3}"))).unwrap();
    assert_eq!(defaulted.compactions[0].threshold, Some(0.3));
    let supplied = load_with(
        &|name| (name == "T").then(|| "0.5".to_owned()),
        threshold(json!("${T:-0.3}")),
    )
    .unwrap();
    assert_eq!(supplied.compactions[0].threshold, Some(0.5));
    let refusal = load_nothing(threshold(json!("${T:-wide}"))).unwrap_err();
    let text = format!("{refusal:#}");
    assert!(
        text.contains("compactions/0/threshold") && text.contains("${T}"),
        "the refusal names the field and the variable: {text}"
    );
}

#[test]
fn a_text_field_keeps_a_substituted_digit_string() {
    let config = load_with(
        &|_| None,
        json!({"contexts":[{"context_id":"work","display_name":"${NAME:-123}"}]}),
    )
    .unwrap();
    assert_eq!(config.contexts[0].display_name.as_deref(), Some("123"));
    let supplied = load_with(
        &|_| Some("456".to_owned()),
        json!({"contexts":[{"context_id":"work","display_name":"${NAME:-123}"}]}),
    )
    .unwrap();
    assert_eq!(supplied.contexts[0].display_name.as_deref(), Some("456"));
}

#[test]
fn explicit_owner_mismatch_and_unknown_authoring_keys_fail() {
    for owner in [json!("did:key:foreign"), json!(null), json!("")] {
        assert!(load(json!({"contexts":[{"node_did":owner,"context_id":"work"}]})).is_err());
    }
    assert!(load(json!({"node":{}})).is_err());
    assert!(load(json!({"old_tool_selections":[]})).is_err());
    assert!(
        load(json!({"contexts":[{"context_id":"work","request_context_template":"removed"}]}))
            .is_err()
    );
}

#[test]
fn sidecar_cannot_escape_or_read_undeclared_assets() {
    for path in [
        "./../private.md",
        "./missing.md",
        "./nested/../../private.md",
        "./prompt\\other.md",
    ] {
        let error =
            load(json!({"contexts":[{"context_id":"work","system_prompt":path}]})).unwrap_err();
        assert!(
            !format!("{error:#}").contains("unexpected asset"),
            "resolver must not receive forbidden path: {error:#}"
        );
    }
    let mut undeclared = manifest();
    undeclared.config = Some("private.json".into());
    let result = load_pack_config(
        &undeclared,
        &PackInstallOptions {
            node_did: "did:key:owner".into(),
        },
        &|_| panic!("invalid manifest must fail before read"),
        &|_| None,
    );
    assert!(result.is_err());
}

#[test]
fn plugin_documents_fixture_loads_slot_authoring_and_literal_prompt_assets() {
    let root = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
    )
    .join("../gents/tests/fixtures/packs/plugin_documents_fixture");
    let manifest: PackManifest =
        serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap()).unwrap();
    let authored_config = crate::pack::load_pack_authoring_config(
        &manifest,
        &PackInstallOptions {
            node_did: "did:key:review-owner".into(),
        },
        &|path| Ok(std::fs::read(root.join(path))?),
        &|_| None,
    )
    .unwrap();
    let config = &authored_config.documents;
    assert_eq!(
        authored_config.value["agents"][0]["inference_profile_id"],
        "gents:inference-slot:coordinator"
    );
    let authored: Value =
        serde_json::from_slice(&std::fs::read(root.join("pack_config.json")).unwrap()).unwrap();
    for (field, prompt_field, resolved) in [
        (
            "contexts",
            "system_prompt",
            config
                .contexts
                .iter()
                .map(|row| row.system_prompt.as_deref().unwrap())
                .collect::<Vec<_>>(),
        ),
        (
            "tasks",
            "prompt_template",
            config
                .tasks
                .iter()
                .map(|row| row.prompt_template.as_str())
                .collect::<Vec<_>>(),
        ),
    ] {
        for (row, prompt) in authored[field].as_array().unwrap().iter().zip(resolved) {
            let path = row[prompt_field]
                .as_str()
                .unwrap()
                .strip_prefix("./")
                .unwrap();
            assert_eq!(prompt, std::fs::read_to_string(root.join(path)).unwrap());
        }
    }
}

#[test]
fn every_fixture_pack_that_ships_a_config_loads_it_cleanly() {
    for name in crate::test_support::fixture_pack_names() {
        let (_guard, copy) = crate::test_support::fixture_pack_copy(&name, &json!({}));
        let root = copy;
        let manifest: PackManifest =
            serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap())
                .unwrap_or_else(|error| panic!("{name} manifest: {error}"));
        crate::pack::validate_manifest(&manifest.name, &manifest)
            .unwrap_or_else(|error| panic!("{name} manifest: {error:#}"));
        if manifest.config.is_none() {
            continue;
        }
        crate::pack::load_pack_authoring_config(
            &manifest,
            &PackInstallOptions {
                node_did: "did:key:fixture-owner".into(),
            },
            &|path| Ok(std::fs::read(root.join(path))?),
            &|_| None,
        )
        .unwrap_or_else(|error| panic!("{name} config: {error:#}"));
    }
}

fn eval_manifest(assets: &[&str]) -> PackManifest {
    serde_json::from_value(json!({
        "manifest_version": 1, "name": "example", "version": "1", "description": "Example",
        "authors": ["Example"], "assets": assets,
        "config": "config/bundle.json",
    }))
    .unwrap()
}

fn eval_config(cases: Value) -> Value {
    json!({"eval_definitions": [{
        "definition_id": "defn",
        "comparability_version": 1,
        "subject": {"kind": "agent"},
        "cases": cases,
    }]})
}

const SIDECAR_CASE: &str = r#"{"case_id":"one","split":"train","stages":[{"stage_id":"s","prompt":"literal ${NOT_INTERPOLATED}","deadline_secs":60,"checks":[{"check":"finding_count","params":{"count":1},"tier":"acceptance"}]}]}"#;

fn load_eval(manifest: &PackManifest, config: Value) -> Result<PackConfig> {
    load_pack_config(
        manifest,
        &PackInstallOptions {
            node_did: "did:key:owner".into(),
        },
        &|path| match path {
            "config/bundle.json" => Ok(serde_json::to_vec(&config)?),
            "config/cases/one.json" => Ok(SIDECAR_CASE.as_bytes().to_vec()),
            "config/cases/bad.json" => {
                Ok(br#"{"case_id":"bad","split":"train","stages":[],"surprise":1}"#.to_vec())
            }
            _ => anyhow::bail!("unexpected asset {path}"),
        },
        &|_| None,
    )
}

#[test]
fn eval_definition_case_sidecars_hydrate_as_literal_cases_beside_inline_ones() {
    let manifest = eval_manifest(&["README.md", "config/bundle.json", "config/cases/one.json"]);
    let inline = json!({"case_id": "two", "split": "validation", "stages": [{
        "stage_id": "s", "prompt": "p", "deadline_secs": 60,
        "checks": [{"check": "finding_count", "params": {"count": 0}, "tier": "acceptance"}],
    }]});
    let config = load_eval(&manifest, eval_config(json!(["./cases/one.json", inline]))).unwrap();
    let definition = &config.eval_definitions[0];
    assert_eq!(definition.node_did, "did:key:owner");
    assert_eq!(
        definition
            .cases
            .iter()
            .map(|case| case.case_id.as_str())
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert_eq!(
        definition.cases[0].stages[0].prompt, "literal ${NOT_INTERPOLATED}",
        "sidecar contents are never interpolated"
    );
    definition.validate().unwrap();
}

#[test]
fn eval_definition_case_sidecars_refuse_undeclared_escaping_bare_and_malformed_paths() {
    let undeclared = load_eval(
        &eval_manifest(&["README.md", "config/bundle.json"]),
        eval_config(json!(["./cases/one.json"])),
    )
    .unwrap_err();
    assert!(
        format!("{undeclared:#}").contains("undeclared pack sidecar: config/cases/one.json"),
        "{undeclared:#}"
    );

    let manifest = eval_manifest(&[
        "README.md",
        "config/bundle.json",
        "config/cases/one.json",
        "config/cases/bad.json",
    ]);
    for path in [
        "./../escape.json",
        "./cases/../../escape.json",
        "cases/one.json",
    ] {
        let error = load_eval(&manifest, eval_config(json!([path]))).unwrap_err();
        assert!(
            !format!("{error:#}").contains("unexpected asset"),
            "the reader must not receive {path}: {error:#}"
        );
    }
    let malformed = load_eval(&manifest, eval_config(json!(["./cases/bad.json"]))).unwrap_err();
    assert!(
        format!("{malformed:#}").contains("./cases/bad.json is not one EvalCase"),
        "{malformed:#}"
    );
}

#[test]
fn skill_instructions_load_from_a_literal_sidecar() {
    let config = load(json!({
        "skills":[{"skill_id":"review","name":"review","instructions":"./prompt.md"}]
    }))
    .unwrap();
    assert_eq!(
        config.skills[0].instructions.as_deref(),
        Some("literal {{ task.input }} ${HOST_SHELL}")
    );
}

#[test]
fn a_pack_that_selects_the_default_agent_is_refused() {
    let error = load(json!({
        "default_agent_selection":{"node_did":"did:key:owner","default_agent_did":"worker"}
    }))
    .unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("unknown field `default_agent_selection`"),
        "{message}"
    );
    assert!(load(json!({})).is_ok());
}

#[test]
fn pack_manifest_refuses_removed_fields() {
    for (field, value) in [
        ("kind", json!("documents")),
        ("ux", json!([])),
        ("external_dependencies", json!([])),
    ] {
        let mut manifest = json!({
            "manifest_version": 1,
            "name": "demo",
            "version": "1.0.0",
            "description": "Demo",
            "authors": ["gents-ai"],
            "assets": ["pack_config.json"],
            "config": "pack_config.json",
        });
        manifest[field] = value;
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let error = crate::pack::PackManifest::from_slice(&bytes).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains(&format!("unknown field `{field}`")),
            "expected unknown field refusal for {field}: {message}"
        );
    }
}

#[test]
fn node_export_schema_and_decoder_accept_materialized_agents() {
    let schema = super::authored_node_export_config_schema();
    let agent_def = &schema["$defs"]["Agent"];
    let required = agent_def["required"].as_array().unwrap();
    assert!(
        required.iter().any(|field| field == "agent_did")
            && required.iter().any(|field| field == "creation_nonce")
            && !required.iter().any(|field| field == "agent_slot"),
        "node export Agent schema must require agent_did and creation_nonce, not agent_slot: {agent_def}"
    );
    let decoded = super::decode_node_export_config(
        json!({
            "node": {"node_did": "did:key:owner"},
            "agents": [{
                "agent_did": "did:key:worker",
                "creation_nonce": "nonce-1",
                "context_id": "ctx",
                "inference_profile_id": "prof"
            }]
        }),
        None,
        &|_| None,
        &|_, _, _| unreachable!(),
    )
    .unwrap();
    assert_eq!(decoded.agents.len(), 1);
    assert_eq!(decoded.agents[0].agent_did, "did:key:worker");
}

#[test]
fn voice_profile_pack_schema_and_loader_accept_null_defaults() {
    let schema = super::authored_pack_config_schema();
    let allows_null = |property: &Value| {
        property["type"] == "null"
            || property["type"]
                .as_array()
                .is_some_and(|types| types.iter().any(|kind| kind == "null"))
            || property["anyOf"]
                .as_array()
                .is_some_and(|branches| branches.iter().any(|branch| branch["type"] == "null"))
    };
    let voice_profile = &schema["$defs"]["VoiceProfile"]["properties"];
    let voice_dictionary = &schema["$defs"]["VoiceDictionary"]["properties"];
    assert!(
        allows_null(&voice_profile["turn"]),
        "authored pack schema must allow null for VoiceProfile.turn: {}",
        voice_profile["turn"]
    );
    assert!(
        allows_null(&voice_profile["dictionary_ids"]),
        "authored pack schema must allow null for VoiceProfile.dictionary_ids: {}",
        voice_profile["dictionary_ids"]
    );
    let voice_speech = &schema["$defs"]["VoiceSpeech"]["properties"];
    assert!(
        allows_null(&voice_speech["options"]),
        "authored pack schema must allow null for VoiceSpeech.options: {}",
        voice_speech["options"]
    );
    assert!(
        allows_null(&voice_dictionary["fillers"]),
        "authored pack schema must allow null for VoiceDictionary.fillers: {}",
        voice_dictionary["fillers"]
    );
    assert!(
        allows_null(&voice_dictionary["corrections"]),
        "authored pack schema must allow null for VoiceDictionary.corrections: {}",
        voice_dictionary["corrections"]
    );

    let config = load(json!({
        "voice_profiles": [{
            "voice_profile_id": "desk",
            "language": "en",
            "transcription": {
                "url": "http://127.0.0.1:8080/v1/audio/transcriptions",
                "model": "whisper-1"
            },
            "speech": {
                "url": "https://voice.example.com/v1/audio/speech",
                "model": "tts-1",
                "sample_rate": 24000,
                "options": null
            },
            "turn": null,
            "dictionary_ids": null
        }],
        "voice_dictionaries": [{
            "dictionary_id": "base",
            "fillers": null,
            "corrections": null
        }]
    }))
    .unwrap();
    assert_eq!(config.voice_profiles.len(), 1);
    let profile = &config.voice_profiles[0];
    assert_eq!(profile.node_did, "did:key:owner");
    assert_eq!(profile.turn, gents_documents::VoiceTurn::default());
    assert!(profile.dictionary_ids.is_empty());
    profile.validate().unwrap();
    assert_eq!(config.voice_dictionaries.len(), 1);
    let dictionary = &config.voice_dictionaries[0];
    assert_eq!(dictionary.node_did, "did:key:owner");
    assert!(dictionary.fillers.is_none());
    assert!(dictionary.corrections.is_empty());
    dictionary.validate().unwrap();
}
