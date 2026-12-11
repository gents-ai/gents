//! `config source`: a plugin workspace written, built, attested by the Node
//! and installed through the pack owner, by an agent with no shell and no
//! file tools. The compiler is stubbed with prebuilt artifacts; the real one
//! is the `__plugin-build` process the stub stands in for. Every case runs
//! the sealed artifact in the real plugin executor.

use super::live_documents::{call, fileless_tool, ok};
use super::*;
use gents_documents::source_workspace::{
    create_receipt, find_workspace, SourceKind, SourceReceiptDocument,
};

#[cfg(target_os = "macos")]
fn sealed_files(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![home.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "pack")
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
    let sealed = sealed_files(&home_path);
    assert!(
        sealed.iter().any(|path| {
            built["digest"]
                .as_str()
                .unwrap()
                .ends_with(path.file_stem().unwrap().to_str().unwrap())
        }),
        "the verified build is sealed by its digest: {sealed:?}"
    );
    let shown = ok(
        &tools,
        json!({"argv":["source","show"],"target_id":"probe"}),
    )
    .await;
    assert_eq!(shown["build"]["outcome"], "verified", "{shown}");
    assert_eq!(shown["build_current"], true, "{shown}");
    assert_eq!(shown["source_digest"], built["source_digest"], "{shown}");
    let ran = ok(&tools, json!({"argv":["source","run"],"target_id":"probe"})).await;
    assert_eq!(ran["output"], json!({"build": 1}), "{ran}");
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
    let sealed = sealed_files(&home_path)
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
    assert_eq!(previewed["pins_to_move"], json!([]), "{previewed}");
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
        previewed["pins_to_move"].as_array().map(Vec::len),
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
    assert_eq!(blocked["pins_to_move"], json!([]), "{blocked}");
    assert_eq!(blocked["pins_left"][0]["pin"], custom, "{blocked}");
    ok(&tools, pin_to(&first["digest"])).await;
    let previewed = ok(&tools, preview.clone()).await;
    assert_eq!(previewed["ready"], true, "{previewed}");
    let moved = ok(&tools, previewed["apply_with"].clone()).await;
    assert_eq!(moved["pins_moved"], previewed["pins_to_move"], "{moved}");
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
    assert_eq!(chained["installed"], true, "{chained}");
    assert_eq!(chained["pins_moved"], moved["pins_moved"], "{chained}");
    assert_ne!(chained["digest"], moved["digest"], "{chained}");
    let moved = chained;

    // The agent that made the workspace deletes its files and the workspace;
    // what it installed stays installed.
    ok(
        &tools,
        json!({"argv":["source","file","delete","probe","tests/smoke.json"]}),
    )
    .await;
    let deleted = ok(
        &tools,
        json!({"argv":["source","delete"],"target_id":"probe"}),
    )
    .await;
    assert_eq!(deleted["deleted"], "probe", "{deleted}");
    assert!(deleted["retire_receipt"].is_string(), "{deleted}");
    let gone = call(
        &tools,
        json!({"argv":["source","show"],"target_id":"probe"}),
    )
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

    let shown = ok(
        &tools,
        json!({"argv":["source","show"],"target_id":"probe"}),
    )
    .await;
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
    let shown = ok(
        &tools,
        json!({"argv":["source","show"],"target_id":"probe"}),
    )
    .await;
    assert_eq!(shown["untrusted_receipts"], 1, "{shown}");
    assert_eq!(shown["build"], Value::Null, "{shown}");
}

/// Writes that race compose instead of losing one another, and a write that
/// is refused is refused before anything is written.
#[nuclei::test]
async fn source_writes_compose_and_refuse_before_writing() {
    let home = tempfile::tempdir().unwrap();
    let (_fixture, tools) = fileless_tool("source-writes", home.path()).await;
    let show = |id: &str| json!({"argv":["source","show"],"target_id":id});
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
