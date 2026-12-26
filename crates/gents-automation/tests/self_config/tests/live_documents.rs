//! Pages and plugin sources held on the node: built through `config` alone by
//! an agent with no shell and no file tools.

use super::*;
use gents_plugin_exec::test_support::self_config::{config, SelfConfigFixture};
use std::{collections::BTreeMap, sync::Arc};

/// A config tool whose agent has bash off, no file tools and no tool root.
pub(super) async fn fileless_tool(
    label: &str,
    home: &std::path::Path,
) -> (SelfConfigFixture, Vec<Box<dyn ToolDyn>>) {
    fileless_tool_guarded(label, home, false).await
}

/// `no_lockout` is the guard an agent editing its own configuration runs
/// under, which refuses a Tools edit that drops a setting.
async fn fileless_tool_guarded(
    label: &str,
    home: &std::path::Path,
    no_lockout: bool,
) -> (SelfConfigFixture, Vec<Box<dyn ToolDyn>>) {
    fileless_tool_under(label, home, no_lockout, None, false).await
}

/// A fileless agent whose Tools also enable the schema tool, which
/// installing a lens or a view source needs.
pub(super) async fn fileless_schema_tool(
    label: &str,
    home: &std::path::Path,
) -> (SelfConfigFixture, Vec<Box<dyn ToolDyn>>) {
    fileless_tool_under(label, home, false, None, true).await
}

/// `ceiling_plugins` is the process ceiling's plugin allowlist; `None` admits all.
async fn fileless_tool_under(
    label: &str,
    home: &std::path::Path,
    no_lockout: bool,
    ceiling_plugins: Option<BTreeSet<String>>,
    schema_tool: bool,
) -> (SelfConfigFixture, Vec<Box<dyn ToolDyn>>) {
    let fixture = gents_automation::test_support::self_config_fixture(label).await;
    fixture.grant_selected_configuration().await;
    fixture.grant_pack_install().await;
    let mut tool_config = config(&["tools"]);
    tool_config.agent_did = fixture.agent_did().to_owned();
    tool_config.preview = true;
    tool_config.no_lockout = no_lockout;
    tool_config.enable_pack_install = true;
    tool_config.enable_pack_authority = true;
    tool_config.ceiling_plugins = ceiling_plugins;
    tool_config.enable_schema_tool = schema_tool;
    assert_eq!(
        tool_config.process_ceiling.file_mode,
        gents_documents::FileToolMode::Off
    );
    assert!(tool_config.process_ceiling.root.is_none());
    let tools = fixture.tools_with_plugins(
        &tool_config,
        Arc::new(gents_plugin_exec::executor::PluginExecutor::new(Some(
            home.to_owned(),
        ))),
    );
    (fixture, tools)
}

pub(super) async fn call(tools: &[Box<dyn ToolDyn>], args: Value) -> Result<Value, String> {
    let text = tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .expect("config registered")
        .call(
            args.to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .map_err(|error| error.to_string())?;
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

pub(super) async fn ok(tools: &[Box<dyn ToolDyn>], args: Value) -> Value {
    call(tools, args.clone())
        .await
        .unwrap_or_else(|error| panic!("{args}: {error}"))
}

pub(super) const MODULE: &str = "import { NAV_AREA, PLUGIN_PAGE_AREA } from '@gents/ux-sdk'\n\
import { jsx } from 'react/jsx-runtime'\n\
export default { id: 'notes', name: 'Notes', register(ctx) {\n\
  ctx.registerMany([\n\
    { id: 'nav', area: NAV_AREA, data: { id: 'notes:nav', label: 'Notes', icon: 'puzzle', to: { name: 'plugin', pluginId: 'notes' }, placement: 'footer' } },\n\
    { id: 'page', area: PLUGIN_PAGE_AREA, render: () => jsx('p', { children: 'Notes' }) },\n\
  ]) } }\n";

#[nuclei::test]
async fn a_fileless_agent_creates_edits_lints_disables_and_removes_a_page() {
    let home = tempfile::tempdir().unwrap();
    let (fixture, tools) = fileless_tool("live-page", home.path()).await;
    fixture.add_collection("type Note { title: String }").await;
    ok(
        &tools,
        json!({
            "argv": ["datastore", "create"],
            "target_id": "notes-tools",
            "set": {
                "entries": [{
                    "kind": "query",
                    "tool_name": "list_notes",
                    "collection": "Note",
                    "fields": ["title"]
                }]
            }
        }),
    )
    .await;
    let data = json!([{"surface": "notes-tools", "tools": ["list_notes"]}]);

    let created = ok(
        &tools,
        json!({"argv":["page","create"],"target_id":"notes","set":{
            "display_name":"Notes","module":MODULE,"css":".notes { gap: 8px }","data":data}}),
    )
    .await;
    assert!(created.to_string().contains("notes"), "{created}");

    let read = ok(&tools, json!({"argv":["page","get"],"target_id":"notes"})).await;
    assert_eq!(read["document"]["module"], MODULE, "{read}");
    assert_eq!(
        read["document"]["data"],
        json!({"surfaces": data}),
        "{read}"
    );
    let listed = ok(&tools, json!({"argv":["page","list"]})).await;
    assert!(listed.to_string().contains("\"notes\""), "{listed}");

    let lint = ok(&tools, json!({"argv":["page","lint"],"target_id":"notes"})).await;
    assert_eq!(lint["admitted"], true, "{lint}");
    // A build without a page renderer has nothing to preview, and says so
    // instead of naming a call that would render nothing.
    if lint["next_call"].is_null() {
        assert!(
            lint["note"]
                .as_str()
                .is_some_and(|note| note.contains("no page renderer")),
            "{lint}"
        );
    } else {
        assert_eq!(
            lint["next_call"]["argv"],
            json!(["ux", "preview", "page/notes"])
        );
    }
    assert_eq!(
        ok(&tools, json!({"argv":["ux","lint","page/notes"]})).await["admitted"],
        true
    );

    let listing = ok(&tools, json!({"argv":["ux","list"]})).await;
    let page = listing["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "page/notes")
        .unwrap_or_else(|| panic!("{listing}"));
    assert_eq!(page["door"], "document", "{page}");
    assert_eq!(page["defaultEnabled"], true, "{page}");
    assert_eq!(page["data"], data, "{page}");
    assert_eq!(
        page["contributes"]["areas"],
        json!(["nav", "plugin.pages"]),
        "{page}"
    );
    let digest = page["digest"].as_str().unwrap().to_owned();
    let module = ok(&tools, json!({"argv":["ux","module","page/notes"]})).await;
    assert_eq!(module["source"], MODULE, "{module}");
    assert_eq!(module["css"], ".notes { gap: 8px }", "{module}");

    let edited = MODULE.replace("children: 'Notes'", "children: 'All notes'");
    ok(
        &tools,
        json!({"argv":["page","update"],"target_id":"notes","set":{"module":edited,"enabled":false}}),
    )
    .await;
    let listing = ok(&tools, json!({"argv":["ux","list"]})).await;
    let page = &listing["items"][0];
    assert_eq!(page["defaultEnabled"], false, "{page}");
    assert_ne!(page["digest"], digest, "an edit changes the listing digest");

    let bad_import = ok(
        &tools,
        json!({"argv":["page","create"],"target_id":"leaky","set":{
            "module":"import fs from 'node:fs'\nexport default { id: 'leaky', register() {} }"}}),
    )
    .await;
    assert!(bad_import.to_string().contains("leaky"), "{bad_import}");
    let lint = ok(&tools, json!({"argv":["page","lint"],"target_id":"leaky"})).await;
    assert_eq!(lint["admitted"], false, "{lint}");

    for (set, expected) in [
        (
            json!({"module": "x".repeat(1024 * 1024 + 1)}),
            "at most 1024 KiB",
        ),
        (
            json!({"module": MODULE, "data": [{"surface":"s","tools":[]}]}),
            "with no tools",
        ),
        (json!({"css": "p{}"}), "module"),
    ] {
        let error = call(
            &tools,
            json!({"argv":["page","create"],"target_id":"refused","set":set}),
        )
        .await
        .unwrap_err();
        assert!(error.contains(expected), "{expected}: {error}");
    }
    let error = call(
        &tools,
        json!({"argv":["page","create"],"target_id":"Not Snake","set":{"module":MODULE}}),
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("snake_case") && error.contains(r#"use \"not_snake\""#),
        "{error}"
    );
    if gents_tools::ux_preview::Renderer::resolve(Some(home.path()), None).is_err() {
        let preview_err = call(&tools, json!({"argv":["ux","preview","page/notes"]}))
            .await
            .unwrap_err();
        let failure: Value =
            serde_json::from_str(&preview_err[preview_err.find('{').unwrap()..]).unwrap();
        assert_eq!(
            failure["recovery"]["next_call"],
            json!({"argv": ["page", "lint"], "target_id": "notes"}),
            "{failure}"
        );
    }

    let preview = ok(
        &tools,
        json!({"argv":["page","preview","delete"],"target_id":"notes"}),
    )
    .await;
    ok(&tools, preview["apply_with"].clone()).await;
    let listing = ok(&tools, json!({"argv":["ux","list"]})).await;
    assert!(
        !listing.to_string().contains("page/notes"),
        "a removed page leaves the listing: {listing}"
    );
}

#[nuclei::test]
async fn page_and_plugin_help_name_the_document_verbs() {
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) = fileless_tool("live-help", home.path()).await;
    let page = call(&tools, json!({"argv":["help","page"]})).await.unwrap();
    let page = page.as_str().unwrap();
    for expected in [
        "create ID",
        "page lint ID",
        "module",
        "Topics:",
        "\"page\",\"create\"",
    ] {
        assert!(page.contains(expected), "{expected}: {page}");
    }
    if gents_tools::ux_preview::Renderer::resolve(Some(home.path()), None).is_ok() {
        assert!(page.contains("ux preview page/ID"), "{page}");
    } else {
        assert!(
            page.contains("no page renderer") && !page.contains("ux preview"),
            "headless help page should omit ux preview: {page}"
        );
    }
    let index = call(&tools, json!({"argv":["help"]})).await.unwrap();
    let index = index.as_str().unwrap();
    assert!(index.contains("source:"), "{index}");
    assert!(!index.contains("plugin-source:"), "{index}");
    let plugin = call(&tools, json!({"argv":["help","plugin"]}))
        .await
        .unwrap();
    let plugin = plugin.as_str().unwrap();
    assert!(plugin.contains("plugin list"), "{plugin}");
    assert!(plugin.contains("plugin run"), "{plugin}");
    assert!(!plugin.contains("plugin build"), "{plugin}");
    let source = call(&tools, json!({"argv":["help","source","plugin"]}))
        .await
        .unwrap();
    assert!(source.as_str().unwrap().contains("tests/"), "{source}");
}

/// `plugin run` is one tool call of the plugin: a `data_calls` round is
/// answered under the calling agent's access and the plugin is re-invoked
/// with the rows, and a request no round serves is an error naming the
/// service and the next call, never the plugin's result.
#[nuclei::test]
async fn plugin_run_drives_the_rounds_a_tool_call_does() {
    use gents_pack::test_support::{asking_plugin_wat, installed_plugin};
    let canned = json!({"data_calls": {"requests": [{"id": "notes", "query": {
        "collection": "Note", "filter": {}, "limit": 5, "fields": ["body"]}}]}});
    let (home, mut record) = installed_plugin(
        &asking_plugin_wat("data_calls", "data_results", &canned, false),
        None,
    );
    record.declaration.data = Some(gents_protocol::job::PluginDataDeclaration {
        collections: vec!["Note".into()],
        ops: vec!["query".into()],
        stamped: BTreeMap::new(),
    });
    gents_pack::plugin::store::write_record(home.path(), &record).unwrap();
    let (fixture, tools) = fileless_tool("plugin-run-rounds", home.path()).await;
    fixture
        .db
        .node
        .add_collection("type Note { body: String }")
        .await
        .unwrap();
    gents_store::config_client::ConfigAccess::transact_local_write(
        &fixture.db.node,
        None,
        "plugin_run_test",
        |txn| {
            Box::pin(async move {
                txn.execute("mutation { add_Note(input: { body: \"kept\" }) { _docID } }")
                    .await
            })
        },
    )
    .await
    .unwrap();
    let coordinate = format!("team/{}", record.name);

    let ran = ok(
        &tools,
        json!({"argv":["plugin","run",coordinate],"options":{"input":{}}}),
    )
    .await;
    assert_eq!(
        ran["output"]["data_results"]["notes"]["result"]["rows"],
        json!([{"body": "kept"}]),
        "{ran}"
    );
    assert!(
        ran["output"]
            .get("data_calls")
            .is_none_or(|asked| asked == true),
        "{ran}"
    );

    // A result that carries a request-shaped field beside its own fields is
    // the plugin's result; the field is pointed out, not turned into a failure.
    let job_request = json!({"requests": [{"id": "a", "child_output": {"slots": ["s"], "offset": 0, "limit": 1}}]});
    let carried = ok(
        &tools,
        json!({"argv":["plugin","run",coordinate],"options":{"input":{"job_calls": job_request}}}),
    )
    .await;
    assert_eq!(carried["output"]["job_calls"], job_request, "{carried}");
    assert!(carried["output"]["data_results"].is_object(), "{carried}");
    let note = carried["unserved"].as_str().unwrap();
    assert!(
        note.contains("output is the plugin's result") && note.contains("job_calls"),
        "{carried}"
    );

    // A plugin the process ceiling does not admit is not run, selected or not.
    let (_ceiling_fixture, under_ceiling) = fileless_tool_under(
        "plugin-run-ceiling",
        home.path(),
        false,
        Some(BTreeSet::from(["other".to_owned()])),
        false,
    )
    .await;
    let refused = call(
        &under_ceiling,
        json!({"argv":["plugin","run",coordinate],"options":{"input":{}}}),
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("was not run")
            && refused.contains("process tool ceiling")
            && refused.contains("it admits other"),
        "{refused}"
    );
}

/// `plugin run` is part of the config tool call it serves: a plugin the
/// calling agent's Tools select with `tool_calls` composes through that
/// call's dispatcher, as the same plugin called as a tool would.
#[nuclei::test]
async fn plugin_run_composes_through_the_dispatcher_of_the_config_call() {
    use gents_automation::test_support::self_config::RecordingEffectDispatcher;
    use gents_loop::tool_effects::ToolEffectDispatcher;
    use gents_pack::test_support::{asking_plugin_wat, installed_plugin};

    let request =
        json!({"tool_calls":{"requests":[{"id":"table","tool_name":"query","arguments":{}}]}});
    let (home, record) = installed_plugin(
        &asking_plugin_wat("tool_calls", "tool_results", &request, false),
        None,
    );
    let coordinate = format!("{}/{}", record.namespace, record.name);
    let fixture = gents_automation::test_support::self_config_fixture("plugin-run-compose").await;
    fixture.grant_selected_configuration().await;
    let mut tool_config = config(&["tools"]);
    tool_config.agent_did = fixture.agent_did().to_owned();
    tool_config.preview = true;
    tool_config.selected_plugins = vec![gents_documents::PluginToolRef {
        plugin: coordinate.clone(),
        digest: None,
        tool_calls: true,
        input_fields: Vec::new(),
        job: None,
    }];
    let tools = fixture.tools_with_plugins(
        &tool_config,
        Arc::new(gents_plugin_exec::executor::PluginExecutor::new(Some(
            home.path().to_owned(),
        ))),
    );
    let dispatcher = Arc::new(RecordingEffectDispatcher::default());
    let envelope = gents_loop::tool::ToolCallEnvelope::default()
        .with_effects(Some(dispatcher.clone() as Arc<dyn ToolEffectDispatcher>));
    let text = tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .expect("config registered")
        .call(
            json!({"argv":["plugin","run",coordinate],"options":{"input":{}}}).to_string(),
            &envelope,
        )
        .await
        .unwrap();
    let ran: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(*dispatcher.0.lock().unwrap(), ["query"], "{ran}");
    assert!(ran["output"].get("tool_results").is_some(), "{ran}");
    assert!(ran.get("unserved").is_none_or(Value::is_null), "{ran}");
}

#[nuclei::test]
async fn page_lint_and_config_validate_check_page_data_against_live_surfaces() {
    let home = tempfile::tempdir().unwrap();
    let fixture = gents_automation::test_support::self_config_fixture("page-data-validate").await;
    fixture.grant_selected_configuration().await;
    fixture.grant_pack_install().await;
    let mut tool_config = config(&["node", "tools"]);
    tool_config.agent_did = fixture.agent_did().to_owned();
    tool_config.preview = true;
    tool_config.enable_pack_install = true;
    let tools = fixture.tools_with_plugins(
        &tool_config,
        Arc::new(gents_plugin_exec::executor::PluginExecutor::new(Some(
            home.path().to_owned(),
        ))),
    );
    fixture
        .add_collection("type Note { title: String author_key: String }")
        .await;
    ok(
        &tools,
        json!({
            "argv": ["datastore", "create"],
            "target_id": "live-surface",
            "set": {
                "entries": [
                    {
                        "kind": "query",
                        "tool_name": "list_notes",
                        "collection": "Note",
                        "fields": ["title"]
                    },
                    {
                        "kind": "create",
                        "tool_name": "create_stamped_note",
                        "collection": "Note",
                        "fields": [
                            {"name": "title", "required": true},
                            {"name": "author_key", "fill": {"source_field": "author_key"}}
                        ]
                    }
                ]
            }
        }),
    )
    .await;
    ok(
        &tools,
        json!({
            "argv": ["datastore", "create"],
            "target_id": "off-surface",
            "set": {
                "enabled": false,
                "entries": [{
                    "kind": "query",
                    "tool_name": "list_off",
                    "collection": "Note",
                    "fields": ["title"]
                }]
            }
        }),
    )
    .await;

    ok(
        &tools,
        json!({
            "argv": ["page", "create"],
            "target_id": "notes",
            "set": {
                "display_name": "Notes",
                "module": MODULE,
                "data": [
                    {"surface": "missing-surface", "tools": ["list_notes"]},
                    {"surface": "off-surface", "tools": ["list_off"]},
                    {"surface": "live-surface", "tools": ["no_such_tool", "create_stamped_note"]}
                ]
            }
        }),
    )
    .await;

    let lint = ok(&tools, json!({"argv": ["page", "lint", "notes"]})).await;
    assert_eq!(lint["admitted"], false, "{lint}");
    let findings = lint["findings"].to_string();
    for expected in [
        "missing-surface",
        "off-surface",
        "disabled",
        "no_such_tool",
        "create_stamped_note",
        "runtime-filled",
    ] {
        assert!(findings.contains(expected), "{expected}: {lint}");
    }

    let validated = ok(&tools, json!({"argv": ["validate"]})).await;
    assert_eq!(validated["valid"], false, "{validated}");
    let errors = validated["errors"].to_string();
    for expected in [
        "missing-surface",
        "off-surface",
        "disabled",
        "no_such_tool",
        "create_stamped_note",
        "runtime-filled",
    ] {
        assert!(errors.contains(expected), "{expected}: {validated}");
    }

    ok(
        &tools,
        json!({
            "argv": ["page", "update"],
            "target_id": "notes",
            "set": {
                "data": [{"surface": "live-surface", "tools": ["list_notes"]}]
            }
        }),
    )
    .await;
    let clean_lint = ok(&tools, json!({"argv": ["page", "lint", "notes"]})).await;
    assert_eq!(clean_lint["admitted"], true, "{clean_lint}");
    assert_eq!(clean_lint["findings"], json!([]), "{clean_lint}");
    let clean_validate = ok(&tools, json!({"argv": ["validate"]})).await;
    assert_eq!(clean_validate["valid"], true, "{clean_validate}");
}

#[nuclei::test]
async fn page_lint_validate_and_ux_data_agree_on_duplicate_tools_and_page_only_surface_schemas() {
    let home = tempfile::tempdir().unwrap();
    let fixture =
        gents_automation::test_support::self_config_fixture("page-data-dup-and-schema").await;
    fixture.grant_selected_configuration().await;
    fixture.grant_pack_install().await;
    let mut tool_config = config(&["node", "tools"]);
    tool_config.agent_did = fixture.agent_did().to_owned();
    tool_config.preview = true;
    tool_config.enable_pack_install = true;
    let tools = fixture.tools_with_plugins(
        &tool_config,
        Arc::new(gents_plugin_exec::executor::PluginExecutor::new(Some(
            home.path().to_owned(),
        ))),
    );
    fixture.add_collection("type Note { title: String }").await;

    let duplicate_entries = json!([
        {"kind": "query", "tool_name": "list_notes", "collection": "Note", "fields": ["title"]},
        {"kind": "query", "tool_name": "list_notes", "collection": "Note", "fields": ["title"]}
    ]);
    let owner = fixture.node_did().to_owned();
    let created = fixture
        .user_access()
        .transact_write("test.page_dup_surface", |txn| {
            let owner = owner.clone();
            let duplicate_entries = duplicate_entries.clone();
            Box::pin(async move {
                let query = "mutation($input: DatastoreToolSurfaceMutationInputArg!) { create_DatastoreToolSurface(input: $input) { _docID } }";
                txn.execute_desired_state_mutation(
                    query,
                    &json!({
                        "input": {
                            "surface_id": "dup-surface",
                            "node_did": owner,
                            "enabled": true,
                            "entries": duplicate_entries
                        }
                    }),
                    gents_store::collection::Collection::DatastoreToolSurface,
                    true,
                )
                .await
            })
        })
        .await
        .unwrap();
    let doc_id = created["data"]["create_DatastoreToolSurface"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let nodes = fixture
        .user_access()
        .execute("{ Node { _docID } }")
        .await
        .unwrap();
    fixture
        .user_access()
        .add_resource_relationship(
            "DatastoreToolSurface",
            &doc_id,
            "parent",
            "nodes",
            nodes["data"]["Node"][0]["_docID"].as_str().unwrap(),
        )
        .await
        .unwrap();
    fixture
        .user_access()
        .add_actor_relationship(
            "DatastoreToolSurface",
            &doc_id,
            "reader",
            &identity::Did::new(fixture.agent_did()).unwrap(),
        )
        .await
        .unwrap();

    ok(
        &tools,
        json!({
            "argv": ["page", "create"],
            "target_id": "notes",
            "set": {
                "display_name": "Notes",
                "module": MODULE,
                "data": [{"surface": "dup-surface", "tools": ["list_notes"]}]
            }
        }),
    )
    .await;

    let lint = ok(&tools, json!({"argv": ["page", "lint", "notes"]})).await;
    assert_eq!(lint["admitted"], false, "{lint}");
    assert!(lint["findings"].to_string().contains("twice"), "{lint}");

    let validated = ok(&tools, json!({"argv": ["validate"]})).await;
    assert_eq!(validated["valid"], false, "{validated}");
    assert!(
        validated["errors"].to_string().contains("twice"),
        "{validated}"
    );

    let runtime_err = gents_session::defra_tools::ux_data::call(
        fixture.user_access(),
        gents_session::defra_tools::ux_data::UxDataCall {
            ux: "page/notes".to_owned(),
            node_did: fixture.node_did().to_owned(),
            surface: "dup-surface".to_owned(),
            tool: "list_notes".to_owned(),
            args: json!({}),
        },
    )
    .await
    .unwrap_err();
    assert!(runtime_err.to_string().contains("twice"), "{runtime_err:#}");

    // Page-only surface with a bad schema field is also schema-validated by `config validate`.
    ok(
        &tools,
        json!({
            "argv": ["datastore", "create"],
            "target_id": "page-only-bad-schema",
            "set": {
                "entries": [{
                    "kind": "query",
                    "tool_name": "list_bad",
                    "collection": "Note",
                    "fields": ["nonexistent_field"]
                }]
            }
        }),
    )
    .await;
    ok(
        &tools,
        json!({
            "argv": ["page", "update"],
            "target_id": "notes",
            "set": {
                "data": [{"surface": "page-only-bad-schema", "tools": ["list_bad"]}]
            }
        }),
    )
    .await;
    let schema_validated = ok(&tools, json!({"argv": ["validate"]})).await;
    assert_eq!(schema_validated["valid"], false, "{schema_validated}");
    assert!(
        schema_validated["errors"]
            .to_string()
            .contains("nonexistent_field"),
        "{schema_validated}"
    );
}
