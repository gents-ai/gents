use super::*;
use gents_plugin_exec::test_support::self_config::{config, SelfConfigFixture};
use std::sync::Arc;

/// A config tool for an agent with no shell and read-write file tools scoped
/// to `root`: the surface the pack loop has to work on alone. `authority` is
/// the Engineer preset's `enable_pack_authority`.
async fn authoring_tool(
    label: &str,
    home: &std::path::Path,
    root: &std::path::Path,
    categories: &[&str],
    authority: bool,
) -> (SelfConfigFixture, Vec<Box<dyn ToolDyn>>) {
    let fixture = gents_automation::test_support::self_config_fixture(label).await;
    fixture.grant_selected_configuration().await;
    fixture.grant_pack_install().await;
    fixture.grant_agent_schema().await;
    fixture.publish_workspace_root(root).await;
    let root = std::fs::canonicalize(root).unwrap();
    let mut tool_config = config(categories);
    tool_config.agent_did = fixture.agent_did().to_owned();
    tool_config.enable_pack_install = true;
    tool_config.enable_pack_authority = authority;
    tool_config.process_ceiling.file_mode = gents_documents::FileToolMode::ReadWrite;
    tool_config.process_ceiling.root = Some(root.clone());
    let tools = fixture.tools_with_plugins(
        &tool_config,
        Arc::new(gents_plugin_exec::executor::PluginExecutor::new(Some(
            home.to_owned(),
        ))),
    );
    tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .unwrap()
        .call(json!({"argv":["tools","update"],"set":{"host":{"root":root,"files":{"mode":"ReadWrite"},"bash":{"mode":"Off"}}}})
                .to_string(), &gents_loop::tool::ToolCallEnvelope::default())
        .await
        .unwrap();
    (fixture, tools)
}

async fn config_json(tools: &[Box<dyn ToolDyn>], argv: &[&str]) -> Value {
    let text = config_call(tools, argv)
        .await
        .unwrap_or_else(|error| panic!("{argv:?}: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{argv:?}: {error}: {text}"))
}

/// Runs one call and records the size of the text the model reads, named by
/// its first three words, against `ceiling`.
async fn config_sized(
    tools: &[Box<dyn ToolDyn>],
    argv: &[&str],
    sizes: &mut Vec<(String, usize, usize)>,
    ceiling: usize,
) -> Value {
    let text = config_call(tools, argv)
        .await
        .unwrap_or_else(|error| panic!("{argv:?}: {error}"));
    let name = argv.iter().take(3).copied().collect::<Vec<_>>().join(" ");
    sizes.push((name, text.len(), ceiling));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{argv:?}: {error}: {text}"))
}

#[nuclei::test]
async fn a_shell_less_agent_takes_a_data_pack_from_scaffold_to_installed() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (fixture, tools) =
        authoring_tool("pack-loop", home.path(), root.path(), &["tools"], false).await;

    let mut sizes = Vec::new();
    config_sized(
        &tools,
        &["pack", "scaffold", "notes_app", "--template", "assets"],
        &mut sizes,
        460,
    )
    .await;
    let added = config_sized(
        &tools,
        &["pack", "add", "schema", "Note", "--dir", "notes_app"],
        &mut sizes,
        360,
    )
    .await;
    assert_eq!(added["next_call"]["argv"][1], "check", "{added}");
    let new_files = added["added"].as_array().unwrap();
    assert!(
        new_files.contains(&json!("schemas/note.graphql"))
            && !new_files.contains(&json!("README.md")),
        "only what this call added: {added}"
    );
    let check = config_sized(&tools, &["pack", "check", "notes_app"], &mut sizes, 350).await;
    assert_eq!(check["problems"], json!([]), "{check}");

    let built = config_sized(&tools, &["pack", "build", "notes_app"], &mut sizes, 420).await;
    let digest = built["digest"].as_str().unwrap().to_owned();
    assert_eq!(built["next_call"]["argv"][1], "preview", "{built}");
    assert_eq!(built["operator_action"], Value::Null, "{built}");
    assert!(built["out"].as_str().unwrap().ends_with(".pack"), "{built}");

    let preview = config_sized(
        &tools,
        &["pack", "preview", "install", "./notes_app"],
        &mut sizes,
        900,
    )
    .await;
    assert_eq!(preview["ready"], true, "{preview}");
    assert_eq!(preview["installed"], false, "{preview}");
    assert_eq!(preview["next_call"], Value::Null, "{preview}");
    assert!(
        preview["note"]
            .as_str()
            .is_some_and(|note| note.contains("Preview only") && note.contains("apply_with")),
        "{preview}"
    );
    assert_eq!(preview["artifact_digest"], digest.as_str(), "{preview}");
    let apply_argv = preview["apply_with"]["argv"].as_array().unwrap();
    assert_eq!(
        &apply_argv[0..2],
        &[json!("pack"), json!("install")],
        "{preview}"
    );
    assert_eq!(
        preview["apply_with"]["options"]["digest"],
        digest.as_str(),
        "{preview}"
    );
    assert_eq!(preview["inference"]["profiles"], Value::Null, "{preview}");

    let installed_text = tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .unwrap()
        .call(
            preview["apply_with"].to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_or_else(|error| panic!("apply_with failed: {error}: {preview}"));
    sizes.push(("pack install apply_with".into(), installed_text.len(), 580));
    let installed: Value = serde_json::from_str(&installed_text).unwrap();
    assert_eq!(installed["artifact_digest"], digest.as_str(), "{installed}");
    gents_automation::test_support::self_config_text::assert_sizes(&sizes);
    let response = fixture
        .user_access()
        .execute("query { Note { run_id } }")
        .await
        .unwrap();
    assert!(response.get("errors").is_none(), "{response}");
}

/// The Engineer installs a pack it wrote, page included, and the page reads
/// exactly as an operator install's does.
#[nuclei::test]
async fn a_shell_less_agent_installs_a_pack_with_a_page() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) =
        authoring_tool("pack-page", home.path(), root.path(), &["tools"], true).await;

    config_json(
        &tools,
        &[
            "pack",
            "scaffold",
            "board",
            "--template",
            "assets",
            "--page",
            "true",
        ],
    )
    .await;
    let lint = config_json(&tools, &["ux", "lint", "board/pages/board/page.js"]).await;
    assert_eq!(lint["admitted"], true, "{lint}");
    config_json(&tools, &["pack", "add", "schema", "Note", "--dir", "board"]).await;

    let built = config_json(&tools, &["pack", "build", "board"]).await;
    assert_eq!(built["next_call"]["argv"][1], "preview", "{built}");
    let digest = built["digest"].as_str().unwrap().to_owned();
    let preview = config_json(&tools, &["pack", "preview", "install", "./board"]).await;
    assert_eq!(preview["ready"], true, "{preview}");
    config_json(&tools, &["pack", "install", "./board", "--digest", &digest]).await;

    let listed = config_json(&tools, &["ux", "list"]).await;
    let page = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|listing| listing["id"] == "page/board")
        .unwrap_or_else(|| panic!("{listed}"));
    assert_eq!(page["defaultEnabled"], true, "{page}");
    let module = config_json(&tools, &["ux", "module", "page/board"]).await;
    assert!(
        module["source"].as_str().unwrap().contains("register"),
        "{module}"
    );
}

/// With the grant, an install gives a plugin the authority it declares and
/// the receipt says what was granted; without it the blockers stand.
#[nuclei::test]
async fn pack_authority_grants_what_a_plugins_pack_asks_for() {
    for authority in [false, true] {
        let (workspace, _artifact, _) =
            gents_pack::pack::plugin_lifecycle::tests::fixture("1.0.0", true);
        let home = tempfile::tempdir().unwrap();
        let (_fixture, tools) = authoring_tool(
            &format!("pack-authority-{authority}"),
            home.path(),
            workspace.path(),
            &["tools"],
            authority,
        )
        .await;

        config_json(&tools, &["pack", "add", "page", "board", "--dir", "source"]).await;
        let built = config_json(&tools, &["pack", "build", "source"]).await;
        let digest = built["digest"].as_str().unwrap();
        let preview = config_json(&tools, &["pack", "preview", "install", "./source"]).await;
        assert_eq!(preview["ready"], authority, "{preview}");
        assert!(
            preview["would_grant"]
                .to_string()
                .contains("HTTP to https://example.invalid"),
            "{preview}"
        );
        let result =
            config_call(&tools, &["pack", "install", "./source", "--digest", digest]).await;
        if !authority {
            result.unwrap_err();
            continue;
        }
        let installed: Value = serde_json::from_str(&result.unwrap()).unwrap();
        assert_eq!(
            installed["granted_authority"][0]["plugin"], "fixture/native_echo",
            "{installed}"
        );
        let record =
            gents_pack::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap();
        assert!(record.granted.is_some(), "the store keeps the grant");
        assert_eq!(
            gents_pack::pack::read_home_install(home.path(), "fixture/native_echo_pack")
                .unwrap()
                .unwrap()
                .installed_via,
            Some(gents_pack::pack::InstalledVia::Operator),
            "pack authority installs as the operator"
        );
        let ran = tools
            .iter()
            .find(|tool| tool.name() == CONFIG_TOOL_NAME)
            .unwrap()
            .call(
                json!({"argv":["plugin","run","fixture/native_echo"],"options":{"input":{}}})
                    .to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap();
        let ran: Value = serde_json::from_str(&ran).unwrap();
        assert_eq!(ran["output"]["native_pack_echo"], "ok", "{ran}");
        let listed = config_json(&tools, &["ux", "list"]).await;
        assert!(
            listed["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|listing| listing["id"] == "page/board"),
            "the page lands with the plugin: {listed}"
        );
    }
}

/// An assets pack carries no documents: its page installs through the home
/// record alone.
#[nuclei::test]
async fn a_shell_less_agent_installs_an_assets_pack_with_a_page() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) =
        authoring_tool("pack-assets", home.path(), root.path(), &["tools"], false).await;
    config_json(
        &tools,
        &[
            "pack",
            "scaffold",
            "board",
            "--template",
            "assets",
            "--page",
            "true",
        ],
    )
    .await;
    let built = config_json(&tools, &["pack", "build", "board"]).await;
    let digest = built["digest"].as_str().unwrap().to_owned();
    let preview = config_json(&tools, &["pack", "preview", "install", "./board"]).await;
    assert_eq!(preview["ready"], true, "{preview}");
    let installed = config_json(&tools, &["pack", "install", "./board", "--digest", &digest]).await;
    assert_eq!(installed["install"]["counts"]["Page"], 1, "{installed}");
    let listed = config_json(&tools, &["ux", "list"]).await;
    assert!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|listing| listing["id"] == "page/board"),
        "the pack's page is listed: {listed}"
    );
    let got = config_json(&tools, &["pack", "get", "./board"]).await;
    assert_eq!(got["installed"]["digest"], digest.as_str(), "{got}");
    assert_eq!(built["out"], "gents.board-0.1.0.pack", "{built}");
    assert_eq!(
        gents_pack::pack::read_home_install(home.path(), "gents/board")
            .unwrap()
            .unwrap()
            .installed_via,
        Some(gents_pack::pack::InstalledVia::SelfConfig),
        "an agent without pack authority is the recorded installer"
    );

    let _removed = config_json(&tools, &["pack", "remove", "gents/board"]).await;
    assert!(
        gents_pack::pack::read_home_install(home.path(), "gents/board")
            .unwrap()
            .is_none()
    );
    let listed = config_json(&tools, &["ux", "list"]).await;
    assert!(
        listed["items"].as_array().unwrap().is_empty(),
        "the removed pack's page is no longer listed: {listed}"
    );
}

#[nuclei::test]
async fn compiling_plugin_source_needs_the_authority_grant() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) =
        authoring_tool("pack-compile", home.path(), root.path(), &["tools"], false).await;
    config_json(
        &tools,
        &["pack", "scaffold", "tool_a", "--template", "plugin-tool"],
    )
    .await;
    for verb in ["build", "test"] {
        let error = config_call(&tools, &["pack", verb, "tool_a"])
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("enable_pack_authority"), "{verb}: {error}");
    }
    assert!(
        !root.path().join("tool_a/target").exists(),
        "nothing is mirrored for a compile that will not run"
    );
    let directory = config_call(&tools, &["pack", "preview", "install", "./tool_a"])
        .await
        .unwrap_err()
        .to_string();
    assert!(
        directory.contains("has plugin source (tool_a)") && directory.contains("build it"),
        "{directory}"
    );
    let checked = config_json(&tools, &["pack", "check", "tool_a"]).await;
    assert_eq!(
        checked["next_call"]["argv"],
        json!(["pack", "build", "tool_a"]),
        "an unbuilt pack points at the build this agent can call: {checked}"
    );
}

/// The build runs through the command sandbox: a builder that tries to write
/// outside the tool root is refused, and its report still reaches the caller.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[nuclei::test]
async fn a_plugin_build_runs_confined_to_the_tool_root() {
    if !gents_session::workspace::sandbox::workspace_write_sandbox_enforced() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let escaped = std::fs::canonicalize(outside.path())
        .unwrap()
        .join("escaped");
    let builder = outside.path().join("builder.sh");
    let whole = "isle ".repeat(1_000);
    let report = json!({"cases":[{
        "plugin":"tool_a","passed":2,
        "failures":["deal.json: output differs from expect at 1 path(s): $.writes: returned [isle... instead of nothing","small.json: returned 1 instead of 2"],
        "shortened":[{"case":"deal.json","returned":{"ok":true,"writes":[&whole]},"expect":{"ok":true}}],
    }]});
    gents_store::test_support::write_executable_script(
        &builder,
        &format!(
            "#!/bin/sh\nprintf stub > \"$2/plugins/tool_a.afb\"\nprintf x > {} 2>/dev/null\ncat <<'REPORT'\n{report}\nREPORT\n",
            escaped.display()
        ),
    )
    .unwrap();
    let _stub = PLUGIN_BUILDER_STUB.lock().await;
    let _builder = gents_store::test_support::EnvVarGuard::set(
        "GENTS_PLUGIN_BUILDER",
        builder.to_str().unwrap(),
    );
    let (_fixture, tools) =
        authoring_tool("pack-sandbox", home.path(), root.path(), &["tools"], true).await;
    config_json(
        &tools,
        &["pack", "scaffold", "tool_a", "--template", "plugin-tool"],
    )
    .await;

    let built = config_json(&tools, &["pack", "build", "tool_a"]).await;
    let expected_sandbox = if cfg!(target_os = "macos") {
        "macos_seatbelt"
    } else {
        "linux_landlock"
    };
    assert_eq!(built["sandbox"], expected_sandbox, "{built}");
    assert!(built["out"].as_str().unwrap().ends_with(".pack"), "{built}");
    assert!(
        !escaped.exists(),
        "the sandbox confines the builder's writes"
    );

    let text = config_call(&tools, &["pack", "test", "tool_a"])
        .await
        .unwrap();
    let tested: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(tested["passed"], 2, "{tested}");
    assert_eq!(tested["failed"], 2, "{tested}");
    assert_eq!(
        tested["next_call"],
        json!({"argv":["pack","test","tool_a"],"options":{"case":"deal.json"}}),
        "{tested}"
    );
    assert!(tested["note"].as_str().unwrap().contains("options.case"));
    assert!(
        !text.contains(&whole[..200]) && tested["plugins"][0].get("shortened").is_none(),
        "the run's result stays short: {text}"
    );
    assert!(
        text.len() <= 900,
        "pack test is {} chars: {text}",
        text.len()
    );

    let tool = tools
        .iter()
        .find(|tool| tool.name() == CONFIG_TOOL_NAME)
        .unwrap();
    let case: Value = serde_json::from_str(
        &tool
            .call(
                tested["next_call"].to_string(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(case["case"], "deal.json", "{case}");
    assert_eq!(case["passed"], false, "{case}");
    assert_eq!(case["returned"]["writes"][0], whole.as_str(), "{case}");
    assert_eq!(case["expect"], json!({"ok":true}), "{case}");

    let small = config_json(&tools, &["pack", "test", "tool_a", "--case", "small"]).await;
    assert_eq!(
        small["failure"], "small.json: returned 1 instead of 2",
        "{small}"
    );
    let unknown = config_call(&tools, &["pack", "test", "tool_a", "--case", "absent"])
        .await
        .unwrap_err()
        .to_string();
    assert!(
        unknown.contains("no plugin case")
            && unknown.contains(r#"{"argv":["pack","test","tool_a"]}"#),
        "{unknown}"
    );
}

#[nuclei::test]
async fn authoring_paths_stay_inside_the_tool_root() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let (_fixture, tools) =
        authoring_tool("pack-root", home.path(), root.path(), &["tools"], false).await;
    let scaffolded = config_json(
        &tools,
        &["pack", "scaffold", "in-side", "--template", "assets"],
    )
    .await;
    assert_eq!(scaffolded["pack"], "in_side", "{scaffolded}");
    assert_eq!(scaffolded["dir"], "in_side", "{scaffolded}");
    assert!(
        scaffolded["renamed"].as_str().unwrap().contains("in-side"),
        "{scaffolded}"
    );
    let outside = config_call(
        &tools,
        &[
            "pack",
            "add",
            "page",
            "board",
            "--dir",
            elsewhere.path().to_str().unwrap(),
        ],
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        outside.contains("outside the allowed tool root"),
        "{outside}"
    );
    let from = config_call(
        &tools,
        &[
            "pack",
            "add",
            "skill",
            "triage",
            "--dir",
            "in_side",
            "--from",
            "/etc/hosts",
        ],
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(from.contains("outside the allowed tool root"), "{from}");
    let at_root = config_call(&tools, &["pack", "build"])
        .await
        .unwrap_err()
        .to_string();
    assert!(at_root.contains("outside the tool root"), "{at_root}");
}

#[nuclei::test]
async fn ux_reads_what_the_desktop_would_load() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("bad.js"), "eval('1')\n").unwrap();
    let (_fixture, tools) =
        authoring_tool("ux-read", home.path(), root.path(), &["tools"], false).await;
    config_json(
        &tools,
        &[
            "pack",
            "scaffold",
            "notes",
            "--template",
            "assets",
            "--page",
            "true",
        ],
    )
    .await;
    let built = config_json(&tools, &["pack", "build", "notes"]).await;
    let digest = built["digest"].as_str().unwrap().to_owned();
    config_json(&tools, &["pack", "install", "./notes", "--digest", &digest]).await;

    let list = config_json(&tools, &["ux", "list"]).await;
    assert_eq!(list["items"][0]["id"], "page/notes", "{list}");
    let module = config_json(&tools, &["ux", "module", "page/notes"]).await;
    assert_eq!(module["truncated"], false, "{module}");
    assert!(
        module["source"].as_str().unwrap().contains("register"),
        "{module}"
    );
    let lint = config_json(&tools, &["ux", "lint", "bad.js"]).await;
    assert_eq!(lint["admitted"], false, "{lint}");
    let outside = config_call(&tools, &["ux", "lint", "/etc/hosts"])
        .await
        .unwrap_err()
        .to_string();
    assert!(
        outside.contains("outside the allowed tool root"),
        "{outside}"
    );
}

#[nuclei::test]
async fn page_help_discloses_detail_per_command_and_topic() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) = authoring_tool(
        "page-help",
        home.path(),
        root.path(),
        &["tools", "automation"],
        false,
    )
    .await;
    let help = |argv: Vec<&'static str>| {
        let tools = &tools;
        async move { config_call(tools, &argv).await.unwrap() }
    };

    let index = help(vec!["help"]).await;
    assert!(
        index.contains("page: a desktop page held on this node"),
        "{index}"
    );

    let page = help(vec!["help", "page"]).await;
    assert!(page.starts_with("page: "), "{page}");
    assert!(page.contains("Topics: "), "{page}");
    assert!(page.contains("\nNext: "), "{page}");

    let topic = help(vec!["help", "page", "data"]).await;
    assert!(topic.contains("pages[].data"), "{topic}");

    let sdk = help(vec!["help", "page", "sdk"]).await;
    assert!(
        sdk.contains("export default {") && sdk.contains("- `Table`: columns, rows"),
        "{sdk}"
    );
    assert!(sdk.contains(r#"["help","page","sdk",NAME]"#), "{sdk}");
    assert!(
        sdk.contains("never\n`--background`") && !sdk.contains("--popover-foreground"),
        "the tokens rule, not the token list: {sdk}"
    );
    assert!(
        !sdk.contains("field names, or { key, label"),
        "props are one read further: {sdk}"
    );
    let table = help(vec!["help", "page", "sdk", "Table"]).await;
    assert!(
        table.starts_with("### Table\n")
            && table.contains("- `defaultSort`: ")
            && table.contains("jsx(Table, {"),
        "{table}"
    );
    assert!(!table.contains("### Stat"), "{table}");
    let two = help(vec!["help", "page", "sdk", "stat", "useQuery"]).await;
    assert!(
        two.contains("### Stat") && two.contains("### useQuery") && two.contains("recoverFields"),
        "{two}"
    );
    let tokens = help(vec!["help", "page", "sdk", "tokens"]).await;
    assert!(tokens.contains("- `--popover-foreground`: "), "{tokens}");
    let unknown = config_call(&tools, &["help", "page", "sdk", "Chart"])
        .await
        .unwrap_err()
        .to_string();
    assert!(
        unknown.contains(r#"[\"help\",\"page\",\"sdk\"] lists them"#),
        "{unknown}"
    );
    let pack = help(vec!["help", "pack"]).await;
    for fact in [
        "options.digest from the preview",
        "A pack directory must be spelled ./DIR",
        "build first, then preview the .pack",
        "Installing does not select model tools",
        "a preview with ready:false supplies no apply call",
        "prefer pack export",
        "options: dir (default NAME), version",
    ] {
        assert!(pack.contains(fact), "{fact}: {pack}");
    }
    gents_automation::test_support::self_config_text::assert_sizes(&[
        ("help page sdk".into(), sdk.len(), 4_800),
        ("help page sdk Table".into(), table.len(), 600),
        ("help page sdk tokens".into(), tokens.len(), 2_800),
        ("help pack".into(), pack.len(), 4_800),
        ("help page".into(), page.len(), 2_200),
    ]);

    let lint = help(vec!["ux", "lint", "--help"]).await;
    assert!(lint.starts_with("ux lint FILE"), "{lint}");
    assert!(!lint.contains("Topics: "), "{lint}");

    let add = help(vec!["help", "pack", "add"]).await;
    assert!(add.starts_with("pack add PART ID"), "{add}");
    let build = help(vec!["pack", "build", "--help"]).await;
    assert!(build.contains("command sandbox"), "{build}");
    let run = help(vec!["task", "run", "--help"]).await;
    assert!(run.contains("options: args"), "{run}");
}

#[nuclei::test]
async fn pack_export_supports_decoupled_dir_and_version_options() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (fixture, tools) = authoring_tool(
        "pack-export-dir-ver",
        home.path(),
        root.path(),
        &["tools"],
        false,
    )
    .await;
    fixture
        .add_collection("type HarborFee { code: String @index(unique: true) amount: Int }")
        .await;

    let exported = config_json(
        &tools,
        &[
            "pack",
            "export",
            "fees",
            "--namespace",
            "harbor",
            "--dir",
            "harbor_fees",
            "--version",
            "1.2.0",
            "--collection",
            "HarborFee",
        ],
    )
    .await;
    assert_eq!(exported["pack"], "fees", "{exported}");
    assert_eq!(exported["version"], "1.2.0", "{exported}");
    assert_eq!(exported["dir"], "harbor_fees", "{exported}");
    let manifest =
        gents_pack::pack::authoring::read_manifest(&root.path().join("harbor_fees")).unwrap();
    assert_eq!(manifest.name, "fees");
    assert_eq!(manifest.metadata.namespace, "harbor");
    assert_eq!(manifest.version, "1.2.0");

    let bad_version = config_call(
        &tools,
        &[
            "pack",
            "export",
            "fees",
            "--dir",
            "harbor_fees_bad",
            "--version",
            "not-semver",
            "--collection",
            "HarborFee",
        ],
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(bad_version.contains("semver"), "{bad_version}");
    assert!(!root.path().join("harbor_fees_bad").exists());
}
