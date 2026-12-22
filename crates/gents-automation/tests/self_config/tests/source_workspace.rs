//! `config source`: workspaces written, built, attested by the Node and
//! installed through their owners, by an agent with no shell and no file
//! tools. A plugin's compiler is stubbed with prebuilt artifacts; the real
//! one is the `__plugin-build` process the stub stands in for. Every plugin
//! case runs the sealed artifact in the real plugin executor. Lens, page and
//! view builds run in process on every platform: a lens in DefraDB's lens
//! runtime, a view in a store of its own.

use super::live_documents::{call, fileless_schema_tool, fileless_tool, ok, MODULE};
use super::*;
use gents_documents::source_workspace::{
    create_receipt, find_workspace, SourceKind, SourceReceiptDocument,
};
use gents_plugin_exec::test_support::self_config::SelfConfigFixture;
use gents_store::config_client::NodePermission;
use gents_tools::builtin::schema_help::{SchemaParams, SchemaTool};

/// Every sealed build under `home` whose name ends in `extension`.
fn sealed_files(home: &std::path::Path, extension: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![home.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == extension)
                && path.parent().and_then(std::path::Path::file_name)
                    == Some(std::ffi::OsStr::new("sealed"))
            {
                found.push(path);
            }
        }
    }
    found
}

#[cfg(target_os = "macos")]
fn installed(home: &std::path::Path) -> Option<String> {
    gents_pack::plugin::store::read_record(home, "node", "probe")
        .ok()
        .map(|record| record.digest)
}

#[cfg(target_os = "macos")]
#[nuclei::test]
async fn a_plugin_workspace_builds_is_attested_and_installs_only_its_verified_build() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let artifact = outside.path().join("probe.afb");
    let write_artifact = |output: &[u8]| {
        std::fs::write(
            &artifact,
            gents_pack::plugin::test_fixtures::build_plugin_afb(
                &gents_pack::plugin::test_fixtures::constant_output_wat(output),
            ),
        )
        .unwrap();
    };
    let builder = outside.path().join("builder.sh");
    let stub = |body: &str| {
        gents_store::test_support::write_executable_script(
            &builder,
            &format!("#!/bin/sh\n{body}\n"),
        )
        .unwrap();
    };
    let compiles = format!("cat {artifact:?} > plugins/probe.afb\nprintf '{{\"cases\":null}}'");
    let _stub = PLUGIN_BUILDER_STUB.lock().await;
    let _builder = gents_store::test_support::EnvVarGuard::set(
        "GENTS_PLUGIN_BUILDER",
        builder.to_str().unwrap(),
    );
    let (_fixture, tools) = fileless_tool("source-workspace", &home_path).await;
    let preview = json!({"argv":["source","preview","install"],"target_id":"probe"});
    let build = json!({"argv":["source","build"],"target_id":"probe"});
    let case = |expect: Value| {
        json!({"argv":["source","file","write","probe","tests/smoke.json"],
            "set":{"text": json!({"input":{},"expect":expect}).to_string()}})
    };

    let created = ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"probe","set":{
            "kind":"plugin","spec":{"language":"rust"},"tags":["demo"],
            "files":{"src/main.rs":"fn main() {}"}}}),
    )
    .await;
    assert_eq!(created["created"]["kind"], "plugin", "{created}");
    assert_eq!(created["created"]["files"], 1, "{created}");
    let listed = ok(
        &tools,
        json!({"argv":["source","list"],"options":{"kind":"plugin","tag":"demo"}}),
    )
    .await;
    assert_eq!(listed["items"][0]["id"], "probe", "{listed}");
    let none = ok(
        &tools,
        json!({"argv":["source","list"],"options":{"tag":"absent"}}),
    )
    .await;
    assert_eq!(none["items"], json!([]), "{none}");
    let read = ok(
        &tools,
        json!({"argv":["source","file","read","probe","src/main.rs"]}),
    )
    .await;
    assert!(read.to_string().contains("fn main() {}"), "{read}");

    let absent = call(&tools, preview.clone()).await.unwrap_err();
    assert!(absent.contains("has no build on this node"), "{absent}");

    // A failed compile and a build with no case are attested as what they
    // are, and neither installs.
    stub("echo 'main.rs:1: expected item' >&2; exit 1");
    let failed = call(&tools, build.clone()).await.unwrap_err();
    assert!(failed.contains("did not compile"), "{failed}");
    assert!(failed.contains("expected item"), "{failed}");
    write_artifact(br#"{"build":1}"#);
    stub(&compiles);
    let uncased = call(&tools, build.clone()).await.unwrap_err();
    assert!(uncased.contains("has no case in tests/"), "{uncased}");
    let unverified = call(&tools, preview.clone()).await.unwrap_err();
    assert!(
        unverified.contains("build is not verified: no_cases"),
        "{unverified}"
    );

    // A failing case names itself; the case alone returns its whole output
    // and is never a verified build.
    ok(&tools, case(json!({"build": 7}))).await;
    let wrong = call(&tools, build.clone()).await.unwrap_err();
    assert!(wrong.contains("1 of 1 cases failed"), "{wrong}");
    assert!(wrong.contains("smoke"), "{wrong}");
    ok(&tools, case(json!({"build": 1}))).await;
    let one = ok(
        &tools,
        json!({"argv":["source","build"],"target_id":"probe","options":{"case":"smoke"}}),
    )
    .await;
    assert_eq!(one["verified"], false, "{one}");
    assert_eq!(one["cases"][0]["output"], json!({"build": 1}), "{one}");
    let restricted = call(&tools, preview.clone()).await.unwrap_err();
    assert!(
        restricted.contains("build is not verified: restricted"),
        "{restricted}"
    );
    assert_eq!(installed(&home_path), None);

    let built = ok(&tools, build.clone()).await;
    assert_eq!(built["verified"], true, "{built}");
    assert_eq!(built["passed"], 1, "{built}");
    let sealed = sealed_files(&home_path, "pack");
    assert!(
        sealed.iter().any(|path| {
            built["digest"]
                .as_str()
                .unwrap()
                .ends_with(path.file_stem().unwrap().to_str().unwrap())
        }),
        "the verified build is sealed by its digest: {sealed:?}"
    );
    let shown = ok(&tools, json!({"argv":["source","get"],"target_id":"probe"})).await;
    assert_eq!(shown["build"]["outcome"], "verified", "{shown}");
    assert_eq!(shown["build_current"], true, "{shown}");
    assert_eq!(shown["source_digest"], built["source_digest"], "{shown}");
    let ran = ok(&tools, json!({"argv":["source","run"],"target_id":"probe"})).await;
    assert_eq!(ran["output"], json!({"build": 1}), "{ran}");
    assert_eq!(ran["dry_run"], json!(true), "{ran}");
    assert_eq!(ran["writes_applied"], json!(false), "{ran}");
    assert!(
        ran["note"]
            .as_str()
            .is_some_and(|note| note.contains("Dry-run")
                && note.contains("NOT applied to DefraDB")
                && note.contains("no execution receipt")),
        "{ran}"
    );
    assert_eq!(installed(&home_path), None, "a run installs nothing");

    // The install publishes only what its preview showed.
    let previewed = ok(&tools, preview.clone()).await;
    assert_eq!(previewed["ready"], true, "{previewed}");
    assert_eq!(previewed["archive_digest"], built["digest"], "{previewed}");
    assert_eq!(previewed["build_receipt_id"], built["receipt_id"]);
    let undigested = call(
        &tools,
        json!({"argv":["source","install"],"target_id":"probe"}),
    )
    .await
    .unwrap_err();
    assert!(undigested.contains("needs options.digest"), "{undigested}");
    let other = call(
        &tools,
        json!({"argv":["source","install"],"target_id":"probe",
            "options":{"digest":format!("sha256:{}", "1".repeat(64))}}),
    )
    .await
    .unwrap_err();
    assert!(other.contains("is not what that preview showed"), "{other}");
    assert_eq!(installed(&home_path), None);

    // A write after the build makes its receipt stale.
    ok(
        &tools,
        json!({"argv":["source","file","edit","probe","src/main.rs"],
            "options":{"old":"fn main() {}","new":"fn main() { }"}}),
    )
    .await;
    let stale = call(&tools, previewed["apply_with"].clone())
        .await
        .unwrap_err();
    assert!(
        stale.contains("changed after its last verified build"),
        "{stale}"
    );
    assert_eq!(installed(&home_path), None);

    // Sealed bytes that are no longer the bytes the receipt names are not
    // installed.
    let rebuilt = ok(&tools, build.clone()).await;
    let sealed = sealed_files(&home_path, "pack")
        .into_iter()
        .find(|path| {
            rebuilt["digest"]
                .as_str()
                .unwrap()
                .ends_with(path.file_stem().unwrap().to_str().unwrap())
        })
        .expect("the rebuild is sealed");
    let bytes = std::fs::read(&sealed).unwrap();
    let mut tampered = bytes.clone();
    let middle = tampered.len() / 2;
    tampered[middle] ^= 0xff;
    std::fs::write(&sealed, &tampered).unwrap();
    let changed = call(&tools, preview.clone()).await.unwrap_err();
    assert!(changed.contains("is no longer on this host"), "{changed}");
    std::fs::remove_file(&sealed).unwrap();
    let missing = call(&tools, preview.clone()).await.unwrap_err();
    assert!(missing.contains("is no longer on this host"), "{missing}");
    assert_eq!(installed(&home_path), None);
    std::fs::write(&sealed, &bytes).unwrap();

    let previewed = ok(&tools, preview.clone()).await;
    assert_eq!(previewed["selections_to_move"], Value::Null, "{previewed}");
    let first = ok(&tools, previewed["apply_with"].clone()).await;
    assert_eq!(first["installed"], true, "{first}");
    assert_eq!(first["plugin"], "node/probe", "{first}");
    assert_eq!(
        installed(&home_path).as_deref(),
        first["digest"].as_str(),
        "{first}"
    );
    assert_eq!(first["build_receipt_id"], rebuilt["receipt_id"], "{first}");
    let receipts = ok(
        &tools,
        json!({"argv":["source","receipts"],"target_id":"probe","options":{"phase":"install"}}),
    )
    .await;
    assert_eq!(receipts["items"][0]["outcome"], "installed", "{receipts}");
    assert_eq!(
        receipts["items"][0]["installed_ref"], first["installed_ref"],
        "{receipts}"
    );

    // The next install moves the pin of the Tools that selected the build
    // it replaces, in the pack owner's own publication.
    let tools_document = ok(&tools, json!({"argv":["tools","get"]})).await;
    let mut integrations = tools_document["document"]["integrations"].clone();
    if !integrations.is_object() {
        integrations = json!({});
    }
    integrations["plugins"] = json!([first["selection"]]);
    ok(
        &tools,
        json!({"argv":["tools","update"],"set":{"integrations":integrations}}),
    )
    .await;
    write_artifact(br#"{"build":2}"#);
    ok(&tools, case(json!({"build": 2}))).await;
    let second = ok(&tools, build.clone()).await;
    assert_ne!(second["artifact_digest"], first["digest"], "{second}");
    let previewed = ok(&tools, preview.clone()).await;
    assert_eq!(
        previewed["selections_to_move"].as_array().map(Vec::len),
        Some(1),
        "{previewed}"
    );

    // A pin changed after the preview is not what the preview showed, and a
    // pin the install would not move makes the preview not ready: the pack
    // owner refuses to publish beside it.
    let pin_to = |digest: &Value| {
        let mut integrations = integrations.clone();
        integrations["plugins"] = json!([{"plugin": "node/probe", "digest": digest}]);
        json!({"argv":["tools","update"],"set":{"integrations":integrations}})
    };
    let custom = json!(format!("sha256:{}", "7".repeat(64)));
    ok(&tools, pin_to(&custom)).await;
    let changed_pin = call(&tools, previewed["apply_with"].clone())
        .await
        .unwrap_err();
    assert!(
        changed_pin.contains("is not what that preview showed"),
        "{changed_pin}"
    );
    assert_eq!(installed(&home_path).as_deref(), first["digest"].as_str());
    let blocked = ok(&tools, preview.clone()).await;
    assert_eq!(blocked["ready"], false, "{blocked}");
    assert_eq!(blocked["digest"], Value::Null, "{blocked}");
    assert_eq!(blocked["apply_with"], Value::Null, "{blocked}");
    assert_eq!(blocked["selections_to_move"], Value::Null, "{blocked}");
    assert_eq!(blocked["pins_left"][0]["pin"], custom, "{blocked}");
    ok(&tools, pin_to(&first["digest"])).await;
    let previewed = ok(&tools, preview.clone()).await;
    assert_eq!(previewed["ready"], true, "{previewed}");
    let moved = ok(&tools, previewed["apply_with"].clone()).await;
    assert_eq!(moved["committed"], true, "{moved}");
    assert_eq!(
        moved["selections_moved"], previewed["selections_to_move"],
        "{moved}"
    );
    assert_eq!(moved["next_call"], Value::Null, "{moved}");
    assert!(
        moved["guidance"]
            .as_str()
            .is_some_and(|text| text.contains("selections_moved")
                && !text.contains("Installed is not selected")),
        "{moved}"
    );
    assert!(moved.get("pins_moved").is_none(), "{moved}");
    assert_eq!(moved["digest"], second["artifact_digest"], "{moved}");
    let after = ok(&tools, json!({"argv":["tools","get"]})).await;
    assert_eq!(
        after["document"]["integrations"]["plugins"][0]["digest"], moved["digest"],
        "{after}"
    );
    assert_eq!(installed(&home_path).as_deref(), moved["digest"].as_str());

    // A verified plugin build installs in the same call when asked to, by
    // the same admission.
    write_artifact(br#"{"build":3}"#);
    ok(&tools, case(json!({"build": 3}))).await;
    let chained = ok(
        &tools,
        json!({"argv":["source","build"],"target_id":"probe","options":{"install":true}}),
    )
    .await;
    assert_eq!(chained["committed"], true, "{chained}");
    assert_eq!(chained["installed"], true, "{chained}");
    assert_eq!(
        chained["selections_moved"], moved["selections_moved"],
        "{chained}"
    );
    assert!(chained.get("pins_moved").is_none(), "{chained}");
    assert_ne!(chained["digest"], moved["digest"], "{chained}");
    let moved = chained;

    // The agent that made the workspace deletes its files and the workspace;
    // what it installed stays installed.
    ok(
        &tools,
        json!({"argv":["source","file","delete","probe","tests/smoke.json"]}),
    )
    .await;
    let no_digest = call(
        &tools,
        json!({"argv":["source","delete"],"target_id":"probe"}),
    )
    .await
    .unwrap_err();
    assert!(no_digest.contains("options.digest"), "{no_digest}");
    let delete_preview = ok(
        &tools,
        json!({"argv":["source","preview","delete"],"target_id":"probe"}),
    )
    .await;
    assert_eq!(delete_preview["committed"], false, "{delete_preview}");
    assert_eq!(
        delete_preview["operation"], "preview delete",
        "{delete_preview}"
    );
    let deleted = ok(&tools, delete_preview["apply_with"].clone()).await;
    assert_eq!(deleted["committed"], true, "{deleted}");
    assert_eq!(deleted["deleted"], "probe", "{deleted}");
    assert!(deleted["retire_receipt"].is_string(), "{deleted}");
    let gone = call(&tools, json!({"argv":["source","get"],"target_id":"probe"}))
        .await
        .unwrap_err();
    assert!(gone.contains("does not exist on this node"), "{gone}");
    let nothing = call(&tools, preview).await.unwrap_err();
    assert!(nothing.contains("no longer exists"), "{nothing}");
    assert_eq!(installed(&home_path).as_deref(), moved["digest"].as_str());
}

/// A receipt the Node did not write is not its attestation, whatever it
/// claims: the Node owner's own "verified" receipt admits nothing.
#[nuclei::test]
async fn a_receipt_the_node_did_not_write_admits_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (fixture, tools) = fileless_tool("source-forged-receipt", home.path()).await;
    let preview = json!({"argv":["source","preview","install"],"target_id":"probe"});
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"probe","set":{
            "kind":"plugin","spec":{"language":"rust"},
            "files":{"src/main.rs":"fn main() {}"}}}),
    )
    .await;
    let absent = call(&tools, preview.clone()).await.unwrap_err();
    assert!(absent.contains("has no build on this node"), "{absent}");

    let shown = ok(&tools, json!({"argv":["source","get"],"target_id":"probe"})).await;
    let node_did = fixture.node_did().to_owned();
    let workspace = fixture
        .agent_access()
        .transact_readonly("test.source.find", |txn| {
            let node_did = &node_did;
            Box::pin(async move { find_workspace(txn, node_did, "probe").await })
        })
        .await
        .unwrap()
        .expect("the workspace exists");
    let forged = SourceReceiptDocument {
        node_doc_id: fixture.node_binding.doc_id.clone(),
        workspace_doc_id: workspace.doc_id.clone(),
        receipt_id: "forged".into(),
        attempt_id: "forged".into(),
        sequence: i64::MAX as u64,
        phase: "build".into(),
        kind: SourceKind::Plugin,
        source_digest: shown["source_digest"].as_str().unwrap().to_owned(),
        inputs: Value::Null,
        toolchain: Value::Null,
        outcome: "verified".into(),
        cases: Value::Null,
        checks: Value::Null,
        archive_digest: Some(format!("sha256:{}", "0".repeat(64))),
        artifact_digest: Some(format!("sha256:{}", "0".repeat(64))),
        artifact_bytes: None,
        build_receipt_id: None,
        installed_ref: None,
        requester_did: fixture.agent_did().to_owned(),
        caused_by_request_doc_id: None,
        caused_by_tool_call_doc_id: None,
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    fixture
        .user_access()
        .transact_write("test.source.forge", |txn| {
            let forged = &forged;
            Box::pin(async move { create_receipt(txn, forged).await })
        })
        .await
        .expect("the Node owner passes the receipt gate");
    let foreign = call(&tools, preview.clone()).await.unwrap_err();
    assert!(
        foreign.contains("has no build attested by this node"),
        "{foreign}"
    );
    let shown = ok(&tools, json!({"argv":["source","get"],"target_id":"probe"})).await;
    assert_eq!(shown["untrusted_receipts"], 1, "{shown}");
    assert_eq!(shown["build"], Value::Null, "{shown}");
}

/// Writes that race compose instead of losing one another, and a write that
/// is refused is refused before anything is written.
#[nuclei::test]
async fn source_writes_compose_and_refuse_before_writing() {
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) = fileless_tool("source-writes", home.path()).await;
    let show = |id: &str| json!({"argv":["source","get"],"target_id":id});
    let create =
        |id: &str, set: Value| json!({"argv":["source","create"],"target_id":id,"set":set});
    ok(
        &tools,
        create(
            "probe",
            json!({"kind":"plugin","spec":{"language":"js"},"description":"kept",
                "files":{"src/main.js":"module.exports = (input) => input;","src/lib.js":"one two"}}),
        ),
    )
    .await;
    let tag = |verb: &str, tag: &str| json!({"argv":["source",verb,"probe",tag]});
    let (alpha, beta) = futures::join!(
        call(&tools, tag("tag", "alpha")),
        call(&tools, tag("tag", "beta"))
    );
    alpha.unwrap();
    beta.unwrap();
    let (untagged, gamma) = futures::join!(
        call(&tools, tag("untag", "alpha")),
        call(&tools, tag("tag", "gamma"))
    );
    untagged.unwrap();
    gamma.unwrap();
    let shown = ok(&tools, show("probe")).await;
    assert_eq!(shown["tags"], json!(["beta", "gamma"]), "{shown}");

    let edit = |old: &str, new: &str| json!({"argv":["source","file","edit","probe","src/lib.js"],"options":{"old":old,"new":new}});
    let (first, second) = futures::join!(
        call(&tools, edit("one", "1")),
        call(&tools, edit("two", "2"))
    );
    first.unwrap();
    second.unwrap();
    let read = ok(
        &tools,
        json!({"argv":["source","file","read","probe","src/lib.js"]}),
    )
    .await;
    assert!(read.to_string().contains("1 2"), "{read}");
    let repeated = call(&tools, edit("one", "1")).await.unwrap_err();
    assert!(!repeated.is_empty());

    for (name, set) in [
        (
            "escaping path",
            json!({"kind":"plugin","spec":{"language":"js"},"files":{"../x.js":"x"}}),
        ),
        (
            "colliding paths",
            json!({"kind":"plugin","spec":{"language":"js"},"files":{"src/A.js":"a","src/a.js":"b"}}),
        ),
        (
            "files not a map",
            json!({"kind":"plugin","spec":{"language":"js"},"files":["src/main.js"]}),
        ),
        (
            "spec of another kind",
            json!({"kind":"plugin","spec":{"language":5}}),
        ),
        (
            "refused tag",
            json!({"kind":"plugin","spec":{"language":"js"},"tags":["Not A Tag"]}),
        ),
    ] {
        call(&tools, create("bad", set)).await.expect_err(name);
        let absent = call(&tools, show("bad")).await.unwrap_err();
        assert!(absent.contains("does not exist"), "{name}: {absent}");
    }
    ok(
        &tools,
        create(
            "bad",
            json!({"kind":"plugin","spec":{"language":"js"},"files":{"src/main.js":"x"}}),
        ),
    )
    .await;

    let refused = call(
        &tools,
        json!({"argv":["source","file","delete","probe","src/lib.js"],"options":{"force":true}}),
    )
    .await
    .unwrap_err();
    assert!(!refused.is_empty());
    ok(
        &tools,
        json!({"argv":["source","file","read","probe","src/lib.js"]}),
    )
    .await;
    for unknown in [
        json!({"argv":["source","create"],"target_id":"other","set":{"kind":"plugin","spec":{"language":"js"}},"options":{"force":true}}),
        json!({"argv":["source","update","probe"],"set":{"description":"x"},"options":{"force":true}}),
        json!({"argv":["source","file","edit","probe","src/lib.js"],"options":{"old":"1","new":"one","force":true}}),
        json!({"argv":["source","file","write","probe","src/new.js"],"set":{"text":"x"},"options":{"force":true}}),
        json!({"argv":["source","build","probe"],"options":{"force":true}}),
        json!({"argv":["source","tag","probe","delta"],"options":{"force":true}}),
    ] {
        call(&tools, unknown.clone())
            .await
            .expect_err(&unknown.to_string());
    }
    let shown = ok(&tools, show("probe")).await;
    assert_eq!(shown["tags"], json!(["beta", "gamma"]), "{shown}");
    assert_eq!(shown["description"], "kept", "{shown}");
    assert!(
        call(&tools, show("other")).await.is_err(),
        "a refused create writes nothing"
    );
    call(
        &tools,
        json!({"argv":["source","build","probe"],"set":{"description":"changed","files":{"../x.js":"x"}}}),
    )
    .await
    .unwrap_err();
    let shown = ok(&tools, show("probe")).await;
    assert_eq!(shown["description"], "kept", "{shown}");
}

#[nuclei::test]
async fn source_help_names_the_verbs_and_the_plugin_layout() {
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) = fileless_tool("source-help", home.path()).await;
    let index = ok(&tools, json!({"argv":["help"]})).await;
    assert!(index.to_string().contains("source: "), "{index}");
    let page = ok(&tools, json!({"argv":["help","source"]})).await;
    let page = page.as_str().unwrap();
    for verb in [
        "source list",
        "source file write ID PATH",
        "source build ID",
        "source preview install ID",
        "source install ID",
        "source receipts ID",
    ] {
        assert!(page.contains(verb), "{verb}: {page}");
    }
    let plugin = ok(&tools, json!({"argv":["help","source","plugin"]})).await;
    let plugin = plugin.as_str().unwrap();
    assert!(
        plugin.contains("tests/NAME.json") && plugin.contains("src/main.EXT"),
        "{plugin}"
    );
    let unknown = call(&tools, json!({"argv":["source","publish","probe"]}))
        .await
        .unwrap_err();
    assert!(unknown.contains("unknown source command"), "{unknown}");
}

/// Every node permission a lens or view install and a migration use.
const SCHEMA_PERMISSIONS: [NodePermission; 4] = [
    NodePermission::CollectionGet,
    NodePermission::CollectionPatch,
    NodePermission::LensCreate,
    NodePermission::ViewAdd,
];

async fn insert(fixture: &SelfConfigFixture, collection: &str, row: Value) {
    let mutation = format!(
        "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
    );
    fixture
        .node_access()
        .transact_write("test.insert", |txn| {
            let (mutation, row) = (&mutation, &row);
            Box::pin(async move {
                txn.execute_with_variables(mutation, &json!({ "input": row }))
                    .await
                    .map(|_| ())
            })
        })
        .await
        .unwrap();
}

async fn rows(fixture: &SelfConfigFixture, collection: &str, fields: &str) -> Value {
    let response = fixture
        .node_access()
        .execute(&format!("{{ {collection} {{ {fields} }} }}"))
        .await
        .unwrap();
    response["data"][collection].clone()
}

async fn schema(
    tool: &SchemaTool,
    argv: &[&str],
    target: &str,
    options: Value,
) -> Result<Value, String> {
    let text = tool
        .call_schema(
            SchemaParams {
                argv: argv.iter().map(|word| (*word).to_owned()).collect(),
                target_id: Some(target.to_owned()),
                options: options.as_object().cloned().unwrap_or_default(),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .map_err(|error| error.to_string())?;
    Ok(serde_json::from_str(&text).unwrap())
}

/// Builds `id` and returns the verified build.
async fn verified(tools: &[Box<dyn ToolDyn>], id: &str) -> Value {
    let built = ok(tools, json!({"argv":["source","build",id]})).await;
    assert_eq!(built["verified"], true, "{built}");
    built
}

/// Previews and installs `id`.
async fn install(tools: &[Box<dyn ToolDyn>], id: &str) -> Value {
    let preview = ok(tools, json!({"argv":["source","preview","install",id]})).await;
    assert_eq!(preview["ready"], true, "{preview}");
    let installed = ok(tools, preview["apply_with"].clone()).await;
    assert_eq!(installed["installed"], true, "{installed}");
    installed
}

fn tamper(home: &std::path::Path, extension: &str) {
    let sealed = sealed_files(home, extension);
    assert_eq!(sealed.len(), 1, "{sealed:?}");
    let mut bytes = std::fs::read(&sealed[0]).unwrap();
    bytes.push(b' ');
    std::fs::write(&sealed[0], bytes).unwrap();
}

#[nuclei::test]
async fn a_preset_lens_builds_installs_and_migrates_old_documents() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_schema_tool("source-lens", &home_path).await;
    fixture
        .grant_agent_node_permissions(&SCHEMA_PERMISSIONS)
        .await;
    fixture.add_collection("type Note { title: String }").await;
    insert(&fixture, "Note", json!({"title": "old"})).await;
    let case = |expect: &str| {
        json!({"input":[{"title":"a"}],"expect":[{"heading":expect}],"roundtrip":true}).to_string()
    };
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"heading","set":{
            "kind":"lens",
            "spec":{"mode":"preset","preset":"rename","arguments":{"src":"title","dst":"heading"},"use":"migration","inverse":true},
            "files":{"tests/rename.json":case("b")}}}),
    )
    .await;

    let tool = fixture
        .schema_tool_at(Some(&home_path))
        .with_tools_category(true);
    let options = json!({
        "patch":[{"op":"add","path":"/Note/Fields/-","value":{"Name":"heading","Kind":"String"}}],
        "migration":{"lenses":[{"source":"heading"}]},
    });
    let preview_update = || {
        schema(
            &tool,
            &["collection", "preview", "update"],
            "Note",
            options.clone(),
        )
    };

    // A case that fails is attested and binds nothing.
    let failed = call(&tools, json!({"argv":["source","build","heading"]}))
        .await
        .unwrap_err();
    assert!(failed.contains("1 of 1 cases failed"), "{failed}");
    let unverified = preview_update().await.unwrap_err();
    assert!(
        unverified.contains("newest build is not verified"),
        "{unverified}"
    );

    ok(
        &tools,
        json!({"argv":["source","file","write","heading","tests/rename.json"],"set":{"text":case("a")}}),
    )
    .await;
    let built = verified(&tools, "heading").await;
    let cid = built["artifact_digest"].clone();
    assert_eq!(
        built["next_call"],
        json!({
            "tool": "db",
            "args": {"argv": ["help", "schema", "collection", "update"]},
        }),
        "a verified lens must never suggest source preview install: {built}"
    );
    assert!(
        built["note"]
            .as_str()
            .is_some_and(|note| note.contains("options.migration") && note.contains("heading")),
        "{built}"
    );
    let checks = built["checks"].to_string();
    assert!(
        checks.contains("abi_admitted") && checks.contains("preset_admits_use"),
        "{built}"
    );
    let ran = ok(
        &tools,
        json!({"argv":["source","run","heading"],"options":{"input":"[{\"title\":\"x\"}]"}}),
    )
    .await;
    assert_eq!(ran["output"], json!([{"heading":"x"}]), "{ran}");
    assert_eq!(ran["dry_run"], json!(true), "{ran}");
    assert_eq!(ran["writes_applied"], json!(false), "{ran}");
    assert_eq!(
        ran["next_call"],
        json!({
            "tool": "db",
            "args": {"argv": ["help", "schema", "collection", "update"]},
        }),
        "source run on a lens must never suggest source preview install: {ran}"
    );
    assert!(
        ran["note"]
            .as_str()
            .is_some_and(|note| note.contains("Dry-run") && note.contains("next_call")),
        "{ran}"
    );

    // Bytes changed under the seal are no build of this receipt.
    let unsealed = tempfile::tempdir().unwrap();
    let copy = |from: &std::path::Path, to: &std::path::Path| {
        std::fs::copy(from, to).unwrap();
    };
    let sealed = sealed_files(&home_path, "wasm");
    let kept = unsealed.path().join("kept.wasm");
    copy(&sealed[0], &kept);
    tamper(&home_path, "wasm");
    let tampered = preview_update().await.unwrap_err();
    assert!(tampered.contains("no longer on this host"), "{tampered}");
    copy(&kept, &sealed[0]);

    // A lens is published only by what binds it.
    let alone = call(
        &tools,
        json!({"argv":["source","preview","install","heading"]}),
    )
    .await
    .unwrap_err();
    assert!(alone.contains("not installed alone"), "{alone}");
    let receipts = ok(
        &tools,
        json!({"argv":["source","receipts","heading"],"options":{"phase":"install"}}),
    )
    .await;
    assert!(!receipts.to_string().contains("installed"), "{receipts}");

    // Binding a lens needs the tools category beside the schema tool.
    let ungranted = schema(
        &fixture.schema_tool_at(Some(&home_path)),
        &["collection", "preview", "update"],
        "Note",
        options.clone(),
    )
    .await
    .unwrap_err();
    assert!(
        ungranted.contains("needs the tools category"),
        "{ungranted}"
    );

    // A patch that carries the lens is refused without set-migration, and
    // changes nothing; with it, old documents read through the lens.
    let preview = preview_update().await.unwrap();
    assert_eq!(preview["metadata"]["migration"][0]["cid"], cid, "{preview}");
    let mut apply = options.clone();
    apply["digest"] = preview["metadata"]["digest"].clone();
    let refused = schema(&tool, &["collection", "update"], "Note", apply.clone())
        .await
        .unwrap_err();
    assert!(refused.contains("set-migration"), "{refused}");
    let refused_json: Value = serde_json::from_str(&refused).unwrap();
    assert_eq!(
        refused_json["recovery"]["missing_permissions"],
        json!(["set-migration"]),
        "{refused_json}"
    );
    assert_eq!(
        rows(&fixture, "Note", "title").await,
        json!([{"title":"old"}])
    );
    fixture
        .grant_agent_node_permissions(&[NodePermission::MigrationSet])
        .await;
    let patched = schema(&tool, &["collection", "update"], "Note", apply)
        .await
        .unwrap();
    assert_eq!(patched["committed"], true, "{patched}");
    assert_eq!(
        patched["next_call"],
        json!({
            "tool": "db",
            "args": {"argv": ["schema", "collection", "preview", "materialize", "Note"]},
        }),
        "{patched}"
    );
    assert_eq!(
        rows(&fixture, "Note", "heading").await,
        json!([{"heading":"old"}])
    );
}

#[nuclei::test]
async fn a_view_lens_is_refused_by_a_migration() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_schema_tool("source-lens-use", &home_path).await;
    fixture
        .grant_agent_node_permissions(&SCHEMA_PERMISSIONS)
        .await;
    fixture
        .grant_agent_node_permissions(&[NodePermission::MigrationSet])
        .await;
    fixture.add_collection("type Tag { label: String }").await;
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"only_a","set":{
            "kind":"lens",
            "spec":{"mode":"preset","preset":"filter","arguments":{"src":"label","value":"a"},"use":"view"},
            "files":{"tests/keep.json":"{\"input\":[{\"label\":\"a\"},{\"label\":\"b\"}],\"expect\":[{\"label\":\"a\"}]}"}}}),
    )
    .await;
    verified(&tools, "only_a").await;
    let tool = fixture
        .schema_tool_at(Some(&home_path))
        .with_tools_category(true);
    let refused = schema(
        &tool,
        &["collection", "preview", "update"],
        "Tag",
        json!({
            "patch":[{"op":"add","path":"/Tag/Fields/-","value":{"Name":"kind","Kind":"String"}}],
            "migration":{"lenses":[{"source":"only_a"}]},
        }),
    )
    .await
    .unwrap_err();
    assert!(
        refused.contains("only_a was built for use view"),
        "{refused}"
    );
    let unbuilt = schema(
        &tool,
        &["collection", "preview", "update"],
        "Tag",
        json!({
            "patch":[{"op":"add","path":"/Tag/Fields/-","value":{"Name":"kind","Kind":"String"}}],
            "migration":{"lenses":[{"source":"absent"}]},
        }),
    )
    .await
    .unwrap_err();
    assert!(unbuilt.contains("does not exist"), "{unbuilt}");
}

/// A migration's cases run each document alone and keep the `_docID` each is
/// given, as DefraDB migrates: a lens that numbers documents across a batch,
/// re-keys one or drops its `_docID` fails as a migration, while the same
/// numbering passes as a view.
#[nuclei::test]
async fn a_migration_lens_runs_each_document_alone_and_keeps_its_doc_id() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_schema_tool("source-lens-doc-ids", &home_path).await;
    fixture
        .grant_agent_node_permissions(&SCHEMA_PERMISSIONS)
        .await;
    let module = |id: &str, lens_use: &str, wat: &str, case: Value| {
        json!({"argv":["source","create"],"target_id":id,"set":{
            "kind":"lens",
            "spec":{"mode":"module","entry":"src/lens.wat","use":lens_use},
            "files":{"src/lens.wat":wat,"tests/case.json":case.to_string()}}})
    };
    let failed = |id: &'static str| {
        let tools = &tools;
        async move {
            call(tools, json!({"argv":["source","build",id]}))
                .await
                .unwrap_err()
        }
    };

    let counter = gents_pack::test_support::appending_lens_wat(r##""n":#"##);
    let numbered = json!({
        "input":[{"t":"a"},{"t":"b"}],
        "expect":[{"t":"a","n":1},{"t":"b","n":2}],
    });
    ok(
        &tools,
        module("numbered_view", "view", &counter, numbered.clone()),
    )
    .await;
    verified(&tools, "numbered_view").await;
    ok(
        &tools,
        module("numbered_migration", "migration", &counter, numbered),
    )
    .await;
    let batched = failed("numbered_migration").await;
    assert!(batched.contains("1 of 1 cases failed"), "{batched}");

    let alone = json!({
        "input":[{"t":"a"},{"_docID":"given","t":"b"}],
        "expect":[{"t":"a","n":1},{"_docID":"given","t":"b","n":1}],
    });
    ok(&tools, module("alone", "migration", &counter, alone)).await;
    verified(&tools, "alone").await;

    let rekeying = gents_pack::test_support::appending_lens_wat(r#""_docID":"changed""#);
    let rekeyed = json!({"input":[{"t":"a"}],"expect":[{"t":"a","_docID":"changed"}]});
    ok(&tools, module("rekeyed", "migration", &rekeying, rekeyed)).await;
    let refused = failed("rekeyed").await;
    assert!(
        refused.contains("1 of 1 cases failed") && refused.contains("_docID"),
        "{refused}"
    );

    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"unkeyed","set":{
            "kind":"lens",
            "spec":{"mode":"preset","preset":"remove","arguments":{"target":"_docID"},"use":"migration"},
            "files":{"tests/drop.json":json!({"input":[{"t":"a"}],"expect":[{"t":"a"}]}).to_string()}}}),
    )
    .await;
    let dropped = failed("unkeyed").await;
    assert!(
        dropped.contains("1 of 1 cases failed") && dropped.contains("_docID"),
        "{dropped}"
    );
}

#[nuclei::test]
async fn a_page_workspace_builds_and_installs_into_the_live_page() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (_fixture, tools) = fileless_tool("source-page", &home_path).await;
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"notes","set":{
            "kind":"page",
            "spec":{"entry":"src/page.js","css":"src/page.css","display_name":"Notes"},
            "files":{"src/page.js":MODULE,"src/page.css":".notes { gap: 8px }"}}}),
    )
    .await;
    let built = verified(&tools, "notes").await;
    assert!(
        built["checks"].to_string().contains("bundle_admitted"),
        "{built}"
    );

    tamper(&home_path, "page");
    let tampered = call(
        &tools,
        json!({"argv":["source","preview","install","notes"]}),
    )
    .await
    .unwrap_err();
    assert!(tampered.contains("no longer on this host"), "{tampered}");
    verified(&tools, "notes").await;

    // A preview binds the page's absence: a page created after it refuses
    // the install, and nothing it showed is published.
    let before = ok(
        &tools,
        json!({"argv":["source","preview","install","notes"]}),
    )
    .await;
    assert_eq!(before["replaces"], false, "{before}");
    ok(
        &tools,
        json!({"argv":["page","create"],"target_id":"notes","set":{
            "display_name":"Raced","module":MODULE}}),
    )
    .await;
    let raced = call(&tools, before["apply_with"].clone())
        .await
        .unwrap_err();
    assert!(raced.contains("not what that preview showed"), "{raced}");
    let page = ok(&tools, json!({"argv":["page","get"],"target_id":"notes"})).await;
    assert_eq!(page["document"]["display_name"], "Raced", "{page}");
    let delete = ok(
        &tools,
        json!({"argv":["page","preview","delete"],"target_id":"notes"}),
    )
    .await;
    ok(&tools, delete["apply_with"].clone()).await;

    let installed = install(&tools, "notes").await;
    assert_eq!(installed["replaced"], false, "{installed}");
    let lint = ok(&tools, json!({"argv":["page","lint","notes"]})).await;
    assert_eq!(lint["admitted"], true, "{lint}");
    let page = ok(&tools, json!({"argv":["page","get"],"target_id":"notes"})).await;
    assert_eq!(page["document"]["module"], MODULE, "{page}");
    assert_eq!(page["document"]["css"], ".notes { gap: 8px }", "{page}");
    assert_eq!(page["document"]["display_name"], "Notes", "{page}");

    // A preview binds the page's revision: a page changed after it refuses
    // the install.
    let replacing = ok(
        &tools,
        json!({"argv":["source","preview","install","notes"]}),
    )
    .await;
    assert_eq!(replacing["replaces"], true, "{replacing}");
    ok(
        &tools,
        json!({"argv":["page","update"],"target_id":"notes","set":{"css":".notes { gap: 2px }"}}),
    )
    .await;
    let changed = call(&tools, replacing["apply_with"].clone())
        .await
        .unwrap_err();
    assert!(
        changed.contains("not what that preview showed"),
        "{changed}"
    );
    let page = ok(&tools, json!({"argv":["page","get"],"target_id":"notes"})).await;
    assert_eq!(page["document"]["css"], ".notes { gap: 2px }", "{page}");

    // A preview of the page as it now is installs over it.
    let reinstalled = install(&tools, "notes").await;
    assert_eq!(reinstalled["replaced"], true, "{reinstalled}");
    let page = ok(&tools, json!({"argv":["page","get"],"target_id":"notes"})).await;
    assert_eq!(page["document"]["css"], ".notes { gap: 8px }", "{page}");

    // A module importing anything but the page SDK fails its check.
    ok(
        &tools,
        json!({"argv":["source","file","write","notes","src/page.js"],
            "set":{"text":format!("import fs from 'fs'\n{MODULE}")}}),
    )
    .await;
    let foreign = call(&tools, json!({"argv":["source","build","notes"]}))
        .await
        .unwrap_err();
    assert!(foreign.contains("a check failed"), "{foreign}");
    assert!(foreign.contains("bundle_admitted"), "{foreign}");

    // A module over 1 MiB is refused before it is stored.
    let oversized = call(
        &tools,
        json!({"argv":["source","file","write","notes","src/page.js"],
            "set":{"text":"x".repeat(1024 * 1024 + 1)}}),
    )
    .await
    .unwrap_err();
    assert!(oversized.contains("TextTooLarge"), "{oversized}");
}

#[nuclei::test]
async fn a_view_workspace_installs_with_and_without_a_lens() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_schema_tool("source-view", &home_path).await;
    fixture
        .grant_agent_node_permissions(&SCHEMA_PERMISSIONS)
        .await;
    fixture.add_collection("type Author { name: String }").await;
    insert(&fixture, "Author", json!({"name": "ada"})).await;
    let case = |expect: Value| {
        json!({"documents":{"Author":[{"name":"ada"}]},"expect":expect}).to_string()
    };

    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"names","set":{
            "kind":"view",
            "spec":{"query":"Author { name }","sdl":"type AuthorName @materialized(if: false) { name: String }"},
            "files":{"tests/one.json":case(json!([{"name":"ada"}]))}}}),
    )
    .await;
    verified(&tools, "names").await;
    let installed = install(&tools, "names").await;
    assert_eq!(installed["lens_id"], Value::Null, "{installed}");
    assert_eq!(
        rows(&fixture, "AuthorName", "name").await,
        json!([{"name":"ada"}])
    );

    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"full_name","set":{
            "kind":"lens",
            "spec":{"mode":"preset","preset":"rename","arguments":{"src":"name","dst":"full"},"use":"view"},
            "files":{"tests/one.json":"{\"input\":[{\"name\":\"a\"}],\"expect\":[{\"full\":\"a\"}]}"}}}),
    )
    .await;
    let view = |cid: &Value| {
        json!({"argv":["source","create"],"target_id":"full_names","set":{
            "kind":"view",
            "spec":{"query":"Author { name }","sdl":"type AuthorFull @materialized(if: false) { full: String }",
                "lens":{"source":"full_name","cid":cid}},
            "files":{"tests/one.json":case(json!([{"full":"ada"}]))}}})
    };

    // A view bound to a lens with no verified build fails its check.
    ok(&tools, view(&json!("sha256:unbuilt"))).await;
    let unverified = call(&tools, json!({"argv":["source","build","full_names"]}))
        .await
        .unwrap_err();
    assert!(unverified.contains("lenses_admitted"), "{unverified}");

    let cid = verified(&tools, "full_name").await["artifact_digest"].clone();
    ok(
        &tools,
        json!({"argv":["source","update","full_names"],"set":{"spec":view(&cid)["set"]["spec"]}}),
    )
    .await;
    verified(&tools, "full_names").await;

    // The lens changing after the view's build unbinds it.
    ok(
        &tools,
        json!({"argv":["source","file","write","full_name","tests/two.json"],
            "set":{"text":"{\"input\":[{\"name\":\"b\"}],\"expect\":[{\"full\":\"b\"}]}"}}),
    )
    .await;
    let stale = call(
        &tools,
        json!({"argv":["source","preview","install","full_names"]}),
    )
    .await
    .unwrap_err();
    assert!(stale.contains("cannot be bound"), "{stale}");
    let rebuilt = verified(&tools, "full_name").await;
    assert_eq!(rebuilt["artifact_digest"], cid, "{rebuilt}");

    let installed = install(&tools, "full_names").await;
    assert_ne!(installed["lens_id"], Value::Null, "{installed}");
    assert_eq!(
        rows(&fixture, "AuthorFull", "full").await,
        json!([{"full":"ada"}])
    );
}

#[nuclei::test]
async fn a_lens_changed_after_its_fence_is_read_refuses_the_view() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_schema_tool("source-view-fence", &home_path).await;
    fixture
        .grant_agent_node_permissions(&SCHEMA_PERMISSIONS)
        .await;
    fixture.add_collection("type Author { name: String }").await;
    insert(&fixture, "Author", json!({"name": "ada"})).await;
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"full_name","set":{
            "kind":"lens",
            "spec":{"mode":"preset","preset":"rename","arguments":{"src":"name","dst":"full"},"use":"view"},
            "files":{"tests/one.json":"{\"input\":[{\"name\":\"a\"}],\"expect\":[{\"full\":\"a\"}]}"}}}),
    )
    .await;
    let cid = verified(&tools, "full_name").await["artifact_digest"].clone();
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"full_names","set":{
            "kind":"view",
            "spec":{"query":"Author { name }","sdl":"type AuthorFull @materialized(if: false) { full: String }",
                "lens":{"source":"full_name","cid":cid}},
            "files":{"tests/one.json":json!({"documents":{"Author":[{"name":"ada"}]},"expect":[{"full":"ada"}]}).to_string()}}}),
    )
    .await;
    verified(&tools, "full_names").await;
    let preview = ok(
        &tools,
        json!({"argv":["source","preview","install","full_names"]}),
    )
    .await;
    assert_eq!(preview["ready"], true, "{preview}");

    // The lens changes after the install read its fences and before the
    // schema change that publishes: the change holds them again and refuses.
    let reached = std::sync::Arc::new(nuclei::sync::Notify::new());
    let release = std::sync::Arc::new(nuclei::sync::Notify::new());
    let installing =
        gents_tools::builtin::self_config::source_admission::fence_pause::after_fences_read(
            reached.clone(),
            release.clone(),
            call(&tools, preview["apply_with"].clone()),
        );
    let changing = async {
        reached.notified().await;
        ok(
            &tools,
            json!({"argv":["source","file","write","full_name","tests/two.json"],
                "set":{"text":"{\"input\":[{\"name\":\"b\"}],\"expect\":[{\"full\":\"b\"}]}"}}),
        )
        .await;
        release.notify_one();
    };
    let (installed, ()) = futures::join!(installing, changing);
    let refused = installed.unwrap_err();
    assert!(
        refused.contains("lens full_name changed after this install was previewed"),
        "{refused}"
    );
    let collections = fixture.node_access().collection_versions().await.unwrap();
    assert!(
        !collections
            .iter()
            .any(|version| version["Name"] == "AuthorFull"),
        "a refused view publishes nothing"
    );
}

#[nuclei::test]
async fn a_materialized_view_workspace_over_a_policy_collection_is_refused_while_virtual_is_admitted(
) {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_schema_tool("source-view-acp", &home_path).await;
    fixture
        .grant_agent_node_permissions(&SCHEMA_PERMISSIONS)
        .await;
    let node_access = fixture.node_access();
    let policy_id = node_access
        .add_document_policy(
            "name: SecretNote access\nresources:\n  - name: secret_notes\n    relations:\n      - name: reader\n        types: [actor]\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n",
        )
        .await
        .unwrap();
    node_access
        .add_collection(&format!(
            "type SecretNote @policy(id: \"{policy_id}\", resource: \"secret_notes\") {{ body: String }}"
        ))
        .await
        .unwrap();
    node_access
        .write(
            "source_view_acp.seed",
            r#"mutation { create_SecretNote(input: {body: "classified"}) { _docID } }"#,
        )
        .await
        .unwrap();

    let case = json!({"documents":{"SecretNote":[{"body":"classified"}]},"expect":[{"body":"classified"}]}).to_string();
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"secret_copy","set":{
            "kind":"view",
            "spec":{"query":"SecretNote { body }","sdl":"type SecretCopy { body: String }"},
            "files":{"tests/one.json":case}}}),
    )
    .await;
    let build_refused = call(&tools, json!({"argv":["source","build","secret_copy"]}))
        .await
        .unwrap_err();
    let build_refused_json: Value =
        serde_json::from_str(&build_refused[build_refused.find('{').unwrap()..]).unwrap();
    assert!(
        build_refused.contains("view_admitted")
            && build_refused.contains("SecretNote")
            && build_refused.contains("@policy"),
        "materialized view over @policy must fail fast at build time: {build_refused}"
    );
    assert_eq!(
        build_refused_json["recovery"]["next_call"],
        json!({
            "tool": "db",
            "args": {"argv": ["help", "schema", "views", "virtual"]}
        }),
        "{build_refused_json}"
    );

    node_access
        .add_collection(&format!(
            "type SecretMetric @policy(id: \"{policy_id}\", resource: \"secret_notes\") {{ label: String ts: DateTime weight: Int }}"
        ))
        .await
        .unwrap();
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"secret_downsample","set":{
            "kind":"view",
            "spec":{
                "query":"SecretMetric { label ts weight }",
                "sdl":"type SecretWindow @downsample(interval: \"1h\", timeField: \"ts\") { label: String source_doc_id: String source_height: Int window_start: DateTime window_end: DateTime count: Int sum: Int }"
            },
            "files":{"tests/one.json":"{\"documents\":{\"SecretMetric\":[]},\"expect\":[]}"}}}),
    )
    .await;
    let downsample_refused = call(
        &tools,
        json!({"argv":["source","build","secret_downsample"]}),
    )
    .await
    .unwrap_err();
    let downsample_json: Value =
        serde_json::from_str(&downsample_refused[downsample_refused.find('{').unwrap()..]).unwrap();
    assert_eq!(
        downsample_json["recovery"]["next_call"],
        json!({
            "tool": "db",
            "args": {"argv": ["help", "schema", "collections", "downsample"]}
        }),
        "{downsample_json}"
    );

    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"virtual_missing_source","set":{
            "kind":"view",
            "spec":{
                "query":"MissingCollection { body }",
                "sdl":"type VirtualMissing { body: String }"
            },
            "files":{"tests/one.json":"{\"documents\":{\"MissingCollection\":[]},\"expect\":[]}"}}}),
    )
    .await;
    let missing_refused = call(
        &tools,
        json!({"argv":["source","build","virtual_missing_source"]}),
    )
    .await
    .unwrap_err();
    let missing_json: Value =
        serde_json::from_str(&missing_refused[missing_refused.find('{').unwrap()..]).unwrap();
    assert_eq!(
        missing_json["recovery"]["next_call"],
        json!({"argv": ["source", "get", "virtual_missing_source"]}),
        "SourceUnknown must not misroute to virtual views help: {missing_json}"
    );
    let refused = call(
        &tools,
        json!({"argv":["source","preview","install","secret_copy"]}),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("not verified"), "{refused}");
    assert!(node_access
        .collection_version("SecretCopy")
        .await
        .unwrap()
        .is_none());

    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"secret_virtual","set":{
            "kind":"view",
            "spec":{"query":"SecretNote { body }","sdl":"type SecretVirtual @materialized(if: false) { body: String }"},
            "files":{"tests/one.json":case}}}),
    )
    .await;
    let built = verified(&tools, "secret_virtual").await;
    assert_eq!(built["failed"], 0, "{built}");
    install(&tools, "secret_virtual").await;
    let agent_rows = fixture
        .agent_access()
        .execute("{ SecretVirtual { body } }")
        .await
        .unwrap()["data"]["SecretVirtual"]
        .clone();
    assert_eq!(
        agent_rows,
        json!([]),
        "agent without document reader grant sees no SecretNote rows through the virtual view"
    );
    assert_eq!(
        rows(&fixture, "SecretVirtual", "body").await,
        json!([{"body":"classified"}])
    );
}

#[nuclei::test]
async fn a_multifile_tsx_page_workspace_builds_and_installs_in_process() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (_fixture, tools) = fileless_tool("source-page-tsx", &home_path).await;
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"tsx_notes","set":{
            "kind":"page",
            "spec":{"entry":"src/page.tsx","css":"src/page.css","display_name":"TSX Notes"},
            "files":{
                "src/page.tsx":"import { NoteCard } from './components/NoteCard';\nexport default { id: 'tsx_notes', name: 'TSX Notes', register(ctx: any) { ctx.registerMany([{ id: 'main', area: 'plugin.pages', render: () => <NoteCard title=\"Hi\" /> }]); } };\n",
                "src/components/NoteCard.tsx":"interface NoteProps { title: string }\nexport function NoteCard({ title }: NoteProps) { return <div className=\"note\">{title}</div>; }\n",
                "src/page.css":".note { color: var(--text); }\n"
            }}}),
    )
    .await;
    let built = verified(&tools, "tsx_notes").await;
    assert_eq!(built["passed"], 0, "{built}");
    assert_eq!(built["failed"], 0, "{built}");
    let installed = install(&tools, "tsx_notes").await;
    assert_eq!(installed["page"], "tsx_notes", "{installed}");
    let lint = ok(&tools, json!({"argv":["page","lint","tsx_notes"]})).await;
    assert_eq!(lint["admitted"], true, "{lint}");
    let page = ok(
        &tools,
        json!({"argv":["page","get"],"target_id":"tsx_notes"}),
    )
    .await;
    let module = page["document"]["module"].as_str().unwrap();
    assert!(module.contains("react/jsx-runtime"), "{module}");
    assert!(!module.contains("interface NoteProps"), "{module}");
}

#[nuclei::test]
async fn an_agent_with_projected_schema_tool_installs_a_lens_backed_view_without_manual_grants() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_schema_tool("source-view-projected-lens", &home_path).await;
    let user_did = identity::Did::new(fixture.user_access.actor_did().unwrap()).unwrap();
    gents_store::identity::GrantSet::HouseholdOwner
        .grant(&fixture.node_access(), &user_did)
        .await
        .unwrap();
    let node_did = fixture.node_did().to_owned();
    let tools_id = format!("{}:tools", fixture.agent_did());
    fixture
        .user_access
        .transact_write("test.enable_schema_tool", |txn| {
            let (node_did, tools_id) = (&node_did, &tools_id);
            Box::pin(async move {
                let (_, mut tools_doc) = gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Tools,
                    node_did,
                    tools_id,
                )
                .await?
                .expect("fixture Tools exists");
                let mut built_ins = tools_doc
                    .get("built_ins")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                built_ins.insert("enable_schema_tool".to_owned(), json!(true));
                tools_doc["built_ins"] = Value::Object(built_ins);
                let plan = gents_documents::DesiredStateApplyPlan::new(vec![
                    gents_documents::DesiredStateApplyDocument {
                        collection: gents_store::collection::Collection::Tools,
                        add: tools_doc.clone(),
                        update: tools_doc,
                    },
                ])?;
                gents_documents::apply_desired_state_plan(
                    txn,
                    &plan,
                    &gents_documents::test_support::AdmitAllProfiles,
                )
                .await
            })
        })
        .await
        .unwrap();
    let agent_did = identity::Did::new(fixture.agent_did()).unwrap();
    assert!(
        fixture
            .db
            .node
            .nac_manager()
            .check_permission(&agent_did, NodePermission::LensCreate)
            .await
            .unwrap(),
        "Tools.built_ins.enable_schema_tool == true must project add-lens onto the Agent"
    );

    fixture.add_collection("type Author { name: String }").await;
    insert(&fixture, "Author", json!({"name": "ada"})).await;
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"full_name","set":{
            "kind":"lens",
            "spec":{"mode":"preset","preset":"rename","arguments":{"src":"name","dst":"full"},"use":"view"},
            "files":{"tests/one.json":"{\"input\":[{\"name\":\"a\"}],\"expect\":[{\"full\":\"a\"}]}"}}}),
    )
    .await;
    let cid = verified(&tools, "full_name").await["artifact_digest"].clone();
    ok(
        &tools,
        json!({"argv":["source","create"],"target_id":"full_names","set":{
            "kind":"view",
            "spec":{"query":"Author { name }","sdl":"type AuthorFull @materialized(if: false) { full: String }",
                "lens":{"source":"full_name","cid":cid}},
            "files":{"tests/one.json":json!({"documents":{"Author":[{"name":"ada"}]},"expect":[{"full":"ada"}]}).to_string()}}}),
    )
    .await;
    verified(&tools, "full_names").await;
    let installed = install(&tools, "full_names").await;
    assert_ne!(installed["lens_id"], Value::Null, "{installed}");
    assert_eq!(
        rows(&fixture, "AuthorFull", "full").await,
        json!([{"full":"ada"}])
    );
}

#[nuclei::test]
async fn a_fileless_agent_without_pack_authority_builds_installs_and_runs_a_multifile_ts_plugin_while_native_is_refused(
) {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let fixture =
        gents_automation::test_support::self_config_fixture("source-ts-no-authority").await;
    fixture.grant_selected_configuration().await;
    fixture.grant_pack_install().await;
    let mut tool_config = gents_plugin_exec::test_support::self_config::config(&["tools"]);
    tool_config.agent_did = fixture.agent_did().to_owned();
    tool_config.preview = true;
    tool_config.enable_pack_install = true;
    tool_config.enable_pack_authority = false;
    let tools = fixture.tools_with_plugins(
        &tool_config,
        std::sync::Arc::new(gents_plugin_exec::executor::PluginExecutor::new(Some(
            home_path.clone(),
        ))),
    );

    ok(
        &tools,
        json!({
            "argv": ["source", "create"],
            "target_id": "ts_math",
            "set": {
                "kind": "plugin",
                "spec": {"language": "ts", "description": "Multiplies in TS."},
                "files": {
                    "src/scale.ts": "export function scale(n: number, factor: number): number { return n * factor; }\n",
                    "src/main.ts": "import { scale } from './scale';\nexport default (input: { n: number }) => ({ out: scale(input.n, 3) });\n",
                    "tests/triple.json": "{\"input\":{\"n\":7},\"expect\":{\"out\":21}}"
                }
            }
        }),
    )
    .await;

    let built = ok(&tools, json!({"argv": ["source", "build", "ts_math"]})).await;
    assert_eq!(built["verified"], true, "{built}");
    assert_eq!(built["passed"], 1, "{built}");

    let receipts = ok(&tools, json!({"argv": ["source", "receipts", "ts_math"]})).await;
    assert_eq!(receipts["items"][0]["outcome"], "verified", "{receipts}");
    let node_access = fixture.node_access();
    let node_did = identity::Did::new(fixture.node_did()).unwrap();
    let stored = node_access
        .transact_readonly("test.read_receipt", |txn| {
            let node_did = &node_did;
            Box::pin(async move {
                let ws = find_workspace(txn, node_did.as_str(), "ts_math")
                    .await?
                    .expect("ts_math workspace");
                gents_documents::source_workspace::attested_receipts(
                    txn,
                    node_did,
                    &ws.doc_id,
                    Some("build"),
                )
                .await
            })
        })
        .await
        .unwrap();
    let toolchain = &stored.own.last().expect("build receipt").document.toolchain;
    assert_eq!(toolchain["place"], "in_process", "{toolchain}");
    assert_eq!(
        toolchain["runtime"], "oxc, afterburner-quickjs-wasm",
        "{toolchain}"
    );

    let ran = ok(
        &tools,
        json!({"argv": ["source", "run", "ts_math"], "options": {"input": "{\"n\":10}"}}),
    )
    .await;
    assert_eq!(ran["output"], json!({"out": 30}), "{ran}");
    assert_eq!(ran["dry_run"], json!(true), "{ran}");
    assert_eq!(ran["writes_applied"], json!(false), "{ran}");
    assert!(
        ran["note"]
            .as_str()
            .is_some_and(|note| note.contains("Dry-run") && note.contains("NOT applied to DefraDB")),
        "{ran}"
    );

    let installed = install(&tools, "ts_math").await;
    assert_eq!(installed["installed"], true, "{installed}");
    assert_eq!(installed["plugin"], "node/ts_math", "{installed}");

    let live = ok(
        &tools,
        json!({"argv": ["plugin", "run", "node/ts_math"], "options": {"input": "{\"n\":14}"}}),
    )
    .await;
    assert_eq!(live["output"], json!({"out": 42}), "{live}");

    // A native Rust plugin without enable_pack_authority is still refused.
    ok(
        &tools,
        json!({
            "argv": ["source", "create"],
            "target_id": "native_probe",
            "set": {
                "kind": "plugin",
                "spec": {"language": "rust"},
                "files": {
                    "src/main.rs": "fn main() {}",
                    "tests/smoke.json": "{\"input\":{},\"expect\":{}}"
                }
            }
        }),
    )
    .await;
    let refused = call(&tools, json!({"argv": ["source", "build", "native_probe"]}))
        .await
        .unwrap_err();
    assert!(
        refused.contains("enable_pack_authority"),
        "native plugin build must require enable_pack_authority: {refused}"
    );
}

#[nuclei::test]
async fn source_list_paginates_with_cursor_and_next_cursor() {
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) = fileless_tool("source-cursor", home.path()).await;
    for id in ["gamma", "alpha", "beta"] {
        ok(
            &tools,
            json!({
                "argv": ["source", "create", id],
                "set": {"kind": "plugin", "spec": {"language": "js"}}
            }),
        )
        .await;
    }
    let page1 = ok(
        &tools,
        json!({"argv": ["source", "list"], "options": {"limit": 2}}),
    )
    .await;
    assert_eq!(page1["items"].as_array().unwrap().len(), 2, "{page1}");
    assert_eq!(page1["items"][0]["id"], "alpha", "{page1}");
    assert_eq!(page1["items"][1]["id"], "beta", "{page1}");
    assert_eq!(page1["page"]["total"], 3, "{page1}");
    assert_eq!(page1["page"]["returned"], 2, "{page1}");
    assert_eq!(page1["page"]["truncated"], true, "{page1}");
    assert_eq!(page1["page"]["next_cursor"], "beta", "{page1}");
    assert!(page1.get("truncated").is_none(), "{page1}");

    let page2 = ok(&tools, page1["next_call"].clone()).await;
    assert_eq!(page2["items"].as_array().unwrap().len(), 1, "{page2}");
    assert_eq!(page2["items"][0]["id"], "gamma", "{page2}");
    assert_eq!(page2["page"]["truncated"], false, "{page2}");
    assert_eq!(page2["page"]["next_cursor"], Value::Null, "{page2}");

    let zero_limit = call(
        &tools,
        json!({"argv": ["source", "list"], "options": {"limit": 0}}),
    )
    .await
    .unwrap_err();
    assert!(
        zero_limit.contains("positive integer"),
        "limit=0 must be refused: {zero_limit}"
    );
}

#[nuclei::test]
async fn source_delete_checks_digest_and_cleanup_removes_source_workspaces() {
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) = fileless_tool("source-delete-cleanup", home.path()).await;
    ok(
        &tools,
        json!({
            "argv": ["source", "create", "ephemeral"],
            "set": {
                "kind": "plugin",
                "spec": {"language": "js"},
                "files": {"src/main.js": "module.exports = () => ({ ok: true });"}
            }
        }),
    )
    .await;

    let missing_digest = call(&tools, json!({"argv": ["source", "delete", "ephemeral"]}))
        .await
        .unwrap_err();
    assert!(
        missing_digest.contains("preview") && missing_digest.contains("delete"),
        "{missing_digest}"
    );

    let preview = ok(
        &tools,
        json!({"argv": ["source", "preview", "delete", "ephemeral"]}),
    )
    .await;
    assert_eq!(preview["committed"], false, "{preview}");
    assert_eq!(preview["operation"], "preview delete", "{preview}");
    assert!(preview["plan_digest"].is_string(), "{preview}");

    // Mutate after preview: stale digest is refused.
    ok(
        &tools,
        json!({
            "argv": ["source", "file", "write", "ephemeral", "src/main.js"],
            "set": {"text": "module.exports = () => ({ ok: 2 });"}
        }),
    )
    .await;
    let stale = call(&tools, preview["apply_with"].clone())
        .await
        .unwrap_err();
    assert!(
        stale.contains("changed after the delete preview"),
        "{stale}"
    );

    // Mixed cleanup preview/remove over both a Page document and a SourceWorkspace
    // runs atomically: a stale digest leaves BOTH intact; a fresh digest removes BOTH.
    ok(
        &tools,
        json!({
            "argv": ["page", "create", "ephemeral_page"],
            "set": {
                "display_name": "Ephemeral",
                "module": "export default { id: 'ephemeral_page', name: 'Ephemeral', register(ctx) { ctx.registerMany([]); } };"
            }
        }),
    )
    .await;
    let cleanup_preview = ok(
        &tools,
        json!({
            "argv": ["cleanup", "preview"],
            "options": {"target": ["page=ephemeral_page", "source=ephemeral"]}
        }),
    )
    .await;
    assert_eq!(cleanup_preview["committed"], false, "{cleanup_preview}");
    let stale_digest = cleanup_preview["plan_digest"].as_str().unwrap().to_owned();
    ok(
        &tools,
        json!({
            "argv": ["source", "file", "write", "ephemeral", "src/main.js"],
            "set": {"text": "module.exports = () => ({ ok: 3 });"}
        }),
    )
    .await;
    let mixed_stale = call(
        &tools,
        json!({
            "argv": ["cleanup", "remove"],
            "options": {
                "target": ["page=ephemeral_page", "source=ephemeral"],
                "digest": stale_digest
            }
        }),
    )
    .await
    .unwrap_err();
    assert!(
        mixed_stale.contains("changed after preview"),
        "{mixed_stale}"
    );
    ok(&tools, json!({"argv": ["page", "get", "ephemeral_page"]})).await;

    let fresh_preview = ok(
        &tools,
        json!({
            "argv": ["cleanup", "preview"],
            "options": {"target": ["page=ephemeral_page", "source=ephemeral"]}
        }),
    )
    .await;
    let digest = fresh_preview["plan_digest"].as_str().unwrap().to_owned();
    let removed = ok(
        &tools,
        json!({
            "argv": ["cleanup", "remove"],
            "options": {
                "target": ["page=ephemeral_page", "source=ephemeral"],
                "digest": digest
            }
        }),
    )
    .await;
    assert_eq!(removed["committed"], true, "{removed}");
    assert!(
        removed["retire_receipts"]["ephemeral"].is_string(),
        "{removed}"
    );
    let gone = call(&tools, json!({"argv": ["source", "get", "ephemeral"]}))
        .await
        .unwrap_err();
    assert!(gone.contains("does not exist"), "{gone}");
    let page_gone = call(&tools, json!({"argv": ["page", "get", "ephemeral_page"]}))
        .await
        .unwrap_err();
    assert!(page_gone.contains("no owned Page"), "{page_gone}");
}

#[nuclei::test]
async fn source_create_is_atomic_and_refuses_experience() {
    let home = tempfile::tempdir().unwrap();
    let (fixture, _) = fileless_tool("source-atomic-exp", home.path()).await;
    let mut cfg = gents_plugin_exec::test_support::self_config::config(&["tools"]);
    cfg.agent_did = fixture.agent_did().to_owned();
    cfg.preview = true;
    cfg.memory_enabled = true;
    let tools = fixture.tools_with_config(&cfg);

    let bad_file = call(
        &tools,
        json!({
            "argv": ["source", "create", "half_baked"],
            "set": {
                "kind": "plugin",
                "spec": {"language": "js"},
                "files": {"../escape.js": "module.exports = () => ({});"}
            }
        }),
    )
    .await
    .unwrap_err();
    assert!(bad_file.contains("refused"), "{bad_file}");
    let absent = call(&tools, json!({"argv": ["source", "get", "half_baked"]}))
        .await
        .unwrap_err();
    assert!(
        absent.contains("does not exist"),
        "invalid set.files must leave no workspace behind: {absent}"
    );

    let exp_err = call(
        &tools,
        json!({
            "argv": ["source", "create", "with_exp"],
            "set": {"kind": "plugin", "spec": {"language": "js"}},
            "experience": {
                "problem_key": "test",
                "what": "create source",
                "rationale": "testing experience refusal",
                "predicted": ["refused"]
            }
        }),
    )
    .await
    .unwrap_err();
    assert!(
        exp_err.contains("memory attempt"),
        "experience on source must be refused with memory attempt guidance: {exp_err}"
    );
}

#[nuclei::test]
async fn source_install_receipts_and_recovery_guidance_are_coherent() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_schema_tool("source-coherence", &home_path).await;
    fixture
        .grant_agent_node_permissions(&SCHEMA_PERMISSIONS)
        .await;
    fixture.add_collection("type Item { label: String }").await;

    // 1. EntryMissing next_call carries set.text.
    ok(
        &tools,
        json!({
            "argv": ["source", "create", "missing_entry"],
            "set": {"kind": "plugin", "spec": {"language": "js"}}
        }),
    )
    .await;
    let missing_err_raw = call(
        &tools,
        json!({"argv": ["source", "build", "missing_entry"]}),
    )
    .await
    .unwrap_err();
    let missing_err: Value = serde_json::from_str(
        missing_err_raw
            .strip_prefix("tool call error: ")
            .unwrap_or(&missing_err_raw),
    )
    .unwrap();
    assert_eq!(
        missing_err["recovery"]["next_call"]["set"]["text"],
        json!(""),
        "{missing_err}"
    );

    // 2. Plugin install with no moved pins emits committed:true, no pins_moved, omits selections_moved.
    ok(
        &tools,
        json!({
            "argv": ["source", "build", "clean_plug"],
            "set": {
                "kind": "plugin",
                "spec": {"language": "js"},
                "files": {
                    "src/main.js": "module.exports = (input) => ({ ok: true });",
                    "tests/one.json": "{\"input\":{},\"expect\":{\"ok\":true}}"
                }
            }
        }),
    )
    .await;
    let installed_plug = install(&tools, "clean_plug").await;
    assert_eq!(installed_plug["committed"], true, "{installed_plug}");
    assert!(
        installed_plug.get("pins_moved").is_none(),
        "{installed_plug}"
    );
    assert!(
        installed_plug.get("selections_moved").is_none(),
        "empty selections_moved must be omitted: {installed_plug}"
    );

    // 3. View install emits committed:true and db query find next_call; stale lens CID emits executable set.spec object.
    ok(
        &tools,
        json!({
            "argv": ["source", "create", "keep_a"],
            "set": {
                "kind": "lens",
                "spec": {"mode": "preset", "preset": "filter", "arguments": {"src": "label", "value": "a"}, "use": "view"},
                "files": {"tests/keep.json": "{\"input\":[{\"label\":\"a\"},{\"label\":\"b\"}],\"expect\":[{\"label\":\"a\"}]}"}
            }
        }),
    )
    .await;
    let built_lens = verified(&tools, "keep_a").await;
    let real_cid = built_lens["artifact_digest"].as_str().unwrap().to_owned();

    ok(
        &tools,
        json!({
            "argv": ["source", "create", "items_a"],
            "set": {
                "kind": "view",
                "spec": {
                    "query": "Item { label }",
                    "sdl": "type ItemsA { label: String }",
                    "lens": {"source": "keep_a", "cid": real_cid}
                },
                "files": {"tests/one.json": "{\"documents\":{\"Item\":[{\"label\":\"a\"},{\"label\":\"b\"}]},\"expect\":[{\"label\":\"a\"}]}"}
            }
        }),
    )
    .await;
    verified(&tools, "items_a").await;

    // Now change lens argument and rebuild lens so items_a's pinned cid is stale.
    ok(
        &tools,
        json!({
            "argv": ["source", "update", "keep_a"],
            "set": {
                "spec": {"mode": "preset", "preset": "filter", "arguments": {"src": "label", "value": "b"}, "use": "view"},
                "files": {"tests/keep.json": "{\"input\":[{\"label\":\"a\"},{\"label\":\"b\"}],\"expect\":[{\"label\":\"b\"}]}"}
            }
        }),
    )
    .await;
    let rebuilt_lens = verified(&tools, "keep_a").await;
    let new_cid = rebuilt_lens["artifact_digest"].as_str().unwrap().to_owned();

    let stale_lens_raw = call(
        &tools,
        json!({"argv": ["source", "preview", "install", "items_a"]}),
    )
    .await
    .unwrap_err();
    let stale_lens_err: Value = serde_json::from_str(
        stale_lens_raw
            .strip_prefix("tool call error: ")
            .unwrap_or(&stale_lens_raw),
    )
    .unwrap();
    let fix_call = &stale_lens_err["recovery"]["next_call"];
    assert!(
        fix_call["set"]["spec"].is_object(),
        "lens_refusal next_call must carry a JSON object for set.spec: {stale_lens_err}"
    );
    assert_eq!(
        fix_call["set"]["spec"]["lens"]["cid"], new_cid,
        "{stale_lens_err}"
    );

    // Apply the returned recovery call directly, update case, rebuild, and install the view.
    ok(&tools, fix_call.clone()).await;
    ok(
        &tools,
        json!({
            "argv": ["source", "file", "write", "items_a", "tests/one.json"],
            "set": {"text": "{\"documents\":{\"Item\":[{\"label\":\"a\"},{\"label\":\"b\"}]},\"expect\":[{\"label\":\"b\"}]}"}
        }),
    )
    .await;
    verified(&tools, "items_a").await;
    let installed_view = install(&tools, "items_a").await;
    assert_eq!(installed_view["committed"], true, "{installed_view}");
    assert_eq!(installed_view["installed"], true, "{installed_view}");
    assert_eq!(
        installed_view["next_call"],
        json!({
            "tool": "db",
            "args": {
                "argv": ["query", "find"],
                "options": {"collection": "ItemsA", "fields": ["label"]}
            }
        }),
        "{installed_view}"
    );
    assert!(
        !installed_view["guidance"]
            .as_str()
            .unwrap_or_default()
            .contains("schema tool"),
        "{installed_view}"
    );
}

#[nuclei::test]
async fn plugin_source_with_node_data_collections_installs_and_binds_pack_identity() {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_tool("source-plugin-data", &home_path).await;
    fixture
        .add_collection("type DeskTicket { subject: String @index(unique: true) status: String }")
        .await;
    ok(
        &tools,
        json!({
            "argv": ["source", "create"],
            "target_id": "probe",
            "set": {
                "kind": "plugin",
                "spec": {
                    "language": "js",
                    "description": "Reads DeskTicket rows.",
                    "data": {"collections": ["DeskTicket"], "ops": ["query"]}
                },
                "files": {
                    "src/main.js": "export default (input) => ({ ok: true, input });\n",
                    "tests/smoke.json": "{\"input\":{},\"expect\":{\"ok\":true,\"input\":{}}}"
                }
            }
        }),
    )
    .await;

    verified(&tools, "probe").await;
    let installed = install(&tools, "probe").await;
    assert_eq!(installed["plugin"], "node/probe", "{installed}");

    let plugin = gents_pack::plugin::store::read_record(&home_path, "node", "probe").unwrap();
    let fields = &plugin.data_collection_fields["DeskTicket"];
    assert!(
        fields.contains(&"status".to_owned()) && fields.contains(&"subject".to_owned()),
        "the node's collection is the plugin's data declaration: {fields:?}"
    );
    assert_eq!(plugin.data_unique_keys["DeskTicket"], [["subject"]]);

    let record = gents_pack::pack::read_home_install_record(&home_path, "node/probe")
        .unwrap()
        .expect("installed plugin pack has a home record");
    let binding = record
        .pack_identity
        .binding()
        .expect("schema-bearing plugin install binds a pack identity via the held runtime");
    assert_eq!(binding.coordinate, "node/probe");
    assert_eq!(
        gents_store::identity::derive_pack_did(
            fixture.db.node_identity.as_ref(),
            "node/probe",
            &binding.install_nonce,
        )
        .unwrap(),
        binding.pack_did
    );
}

#[nuclei::test]
async fn verified_view_lens_build_never_suggests_source_preview_install_and_relation_view_source_fails_as_check(
) {
    let home = tempfile::tempdir().unwrap();
    let home_path = std::fs::canonicalize(home.path()).unwrap();
    let (fixture, tools) = fileless_schema_tool("source-lens-and-relation-view", &home_path).await;
    fixture
        .grant_agent_node_permissions(&SCHEMA_PERMISSIONS)
        .await;

    ok(
        &tools,
        json!({
            "argv": ["source", "create", "only_open"],
            "set": {
                "kind": "lens",
                "spec": {"mode": "preset", "preset": "filter", "arguments": {"src": "status", "value": "open"}, "use": "view"},
                "files": {"tests/keep.json": "{\"input\":[{\"status\":\"open\"},{\"status\":\"closed\"}],\"expect\":[{\"status\":\"open\"}]}"}
            }
        }),
    )
    .await;
    for install_flag in [false, true] {
        let built = ok(
            &tools,
            json!({
                "argv": ["source", "build", "only_open"],
                "options": {"install": install_flag}
            }),
        )
        .await;
        assert_eq!(built["verified"], true, "{built}");
        assert_eq!(
            built["next_call"],
            json!({"argv": ["help", "source", "view"]}),
            "view lens build must never suggest source preview install: {built}"
        );
        let cid = built["artifact_digest"].as_str().unwrap();
        assert!(
            built["note"]
                .as_str()
                .is_some_and(|note| note.contains("spec.lens") && note.contains(cid)),
            "{built}"
        );
    }

    let install_without_digest = call(&tools, json!({"argv": ["source", "install", "only_open"]}))
        .await
        .unwrap_err();
    let install_err_json: Value =
        serde_json::from_str(&install_without_digest[install_without_digest.find('{').unwrap()..])
            .unwrap();
    assert!(
        install_without_digest.contains("not installed alone"),
        "{install_without_digest}"
    );
    assert_ne!(
        install_err_json["recovery"]["next_call"]["argv"],
        json!(["source", "preview", "install", "only_open"]),
        "{install_err_json}"
    );

    fixture
        .add_collection("type Author { name: String }\ntype Book { title: String author: Author }")
        .await;
    ok(
        &tools,
        json!({
            "argv": ["source", "create", "book_titles"],
            "set": {
                "kind": "view",
                "spec": {
                    "query": "Book { title }",
                    "sdl": "type BookTitles { title: String }"
                },
                "files": {"tests/one.json": "{\"documents\":{\"Book\":[{\"title\":\"a\"}]},\"expect\":[{\"title\":\"a\"}]}"}
            }
        }),
    )
    .await;
    let err = call(&tools, json!({"argv": ["source", "build", "book_titles"]}))
        .await
        .unwrap_err();
    assert!(
        err.contains("a check failed")
            && err.contains("sources_copied")
            && err.contains("relation"),
        "unsupported relation source must fail as a structured check: {err}"
    );
    let receipts = ok(
        &tools,
        json!({"argv": ["source", "receipts", "book_titles"], "options": {"phase": "build"}}),
    )
    .await;
    assert_eq!(
        receipts["items"][0]["outcome"], "checks_failed",
        "{receipts}"
    );
}
