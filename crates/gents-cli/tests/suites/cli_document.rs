use crate::support::*;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use uuid::Uuid;

/// `document create` publishes only application collections, signed by the
/// held User against SDL it authored; canonical collections have their own
/// publication owners.
const NOTE_SDL: &str =
    "type CliDocumentNote {\n    note_id: String\n    objective: String\n    status: String\n}\n";

fn write_note_sdl(dir: &Path) -> Result<PathBuf> {
    let path = dir.join("cli_document_note.graphql");
    fs::write(&path, NOTE_SDL)?;
    Ok(path)
}

fn apply_note_schema(home_dir: &Path, graphql: &str, sdl: &str) -> Result<()> {
    run_cli_json(
        home_dir,
        &[
            "utils",
            "data",
            "schema",
            "apply",
            "--graphql",
            graphql,
            sdl,
        ],
    )?;
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn document_create_signs_as_the_home_principal_and_keeps_schema_validation() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    fs::create_dir_all(&home_dir)?;
    let sdl = write_note_sdl(tempdir.path())?;
    let sdl = sdl.to_str().context("utf-8 SDL path")?;
    let agent_name = format!("cli-document-{}", Uuid::new_v4().simple());
    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--inference-url",
            "http://127.0.0.1:9/v1",
            "--model-name",
            "m",
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let (mut serve, port, _) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    let graphql = graphql_url(port);
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;
    apply_note_schema(&home_dir, &graphql, sdl)?;

    let note_id = format!("note-{}", Uuid::new_v4().simple());
    let fields = serde_json::json!({
        "note_id": note_id,
        "objective": "created by the operator \"command\"",
        "status": "paused",
    })
    .to_string();
    let created = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "document",
            "create",
            "CliDocumentNote",
            "--schema",
            sdl,
            "--graphql",
            &graphql,
            "--json",
            &fields,
        ],
    )?;
    assert_eq!(created["collection"], "CliDocumentNote");
    let doc_id = created["doc_id"].as_str().context("doc_id")?;

    let rows = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "query",
            "--graphql",
            &graphql,
            "--collection",
            "CliDocumentNote",
            "--field",
            "_docID",
            "--field",
            "objective",
            "--filter",
            &format!(r#"{{"note_id":{{"_eq":"{note_id}"}}}}"#),
        ],
    )?;
    assert_eq!(rows["returned_count"], 1, "{rows}");
    assert_eq!(rows["results"][0]["_docID"], doc_id);
    assert_eq!(
        rows["results"][0]["objective"].as_str(),
        Some(r#"created by the operator "command""#)
    );

    let unknown_field = run_cli_failure_stderr(
        &home_dir,
        &[
            "utils",
            "data",
            "document",
            "create",
            "CliDocumentNote",
            "--schema",
            sdl,
            "--graphql",
            &graphql,
            "--json",
            r#"{"no_such_field":"x"}"#,
        ],
    )?;
    assert!(unknown_field.contains("no_such_field"), "{unknown_field}");

    let metadata_field = run_cli_failure_stderr(
        &home_dir,
        &[
            "utils",
            "data",
            "document",
            "create",
            "CliDocumentNote",
            "--schema",
            sdl,
            "--graphql",
            &graphql,
            "--json",
            r#"{"_docID":"not-an-input"}"#,
        ],
    )?;
    assert!(
        metadata_field.contains("no field \"_docID\""),
        "{metadata_field}"
    );

    let unknown_collection = run_cli_failure_stderr(
        &home_dir,
        &[
            "utils",
            "data",
            "document",
            "create",
            "NoSuchCollection",
            "--schema",
            sdl,
            "--graphql",
            &graphql,
            "--json",
            r#"{"a":"b"}"#,
        ],
    )?;
    assert!(
        unknown_collection.contains("NoSuchCollection"),
        "{unknown_collection}"
    );

    let goal_schema = crate::support::fs::workspace_root()?
        .join("crates/gents-schemas/schemas/agent/goal.graphql")
        .to_string_lossy()
        .into_owned();
    let canonical = run_cli_failure_stderr(
        &home_dir,
        &[
            "utils",
            "data",
            "document",
            "create",
            "Goal",
            "--schema",
            &goal_schema,
            "--graphql",
            &graphql,
            "--json",
            r#"{"goal_id":"g","objective":"o"}"#,
        ],
    )?;
    assert!(
        canonical.contains("dedicated publication owner"),
        "{canonical}"
    );

    // With the runtime stopped, the home's owned node publishes through its signed loopback
    // endpoint, still as the held User and against the live authored schema.
    serve.child.kill()?;
    serve.child.wait()?;
    let offline = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "document",
            "create",
            "CliDocumentNote",
            "--schema",
            sdl,
            "--json",
            r#"{"note_id":"offline","objective":"o","status":"paused"}"#,
        ],
    )?;
    assert_eq!(offline["collection"], "CliDocumentNote");
    let offline_id = offline["doc_id"].as_str().context("offline doc_id")?;
    assert_ne!(offline_id, doc_id);
    let rows = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "query",
            "--collection",
            "CliDocumentNote",
            "--field",
            "_docID",
            "--filter",
            r#"{"note_id":{"_eq":"offline"}}"#,
        ],
    )?;
    assert_eq!(rows["returned_count"], 1, "{rows}");
    assert_eq!(rows["results"][0]["_docID"], offline_id);
    let offline_unknown = run_cli_failure_stderr(
        &home_dir,
        &[
            "utils",
            "data",
            "document",
            "create",
            "CliDocumentNote",
            "--schema",
            sdl,
            "--json",
            r#"{"no_such_field":"x"}"#,
        ],
    )?;
    assert!(
        offline_unknown.contains("no_such_field"),
        "{offline_unknown}"
    );
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn document_create_cannot_write_to_a_home_it_does_not_own() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("served");
    let other_dir = tempdir.path().join("other");
    fs::create_dir_all(&home_dir)?;
    fs::create_dir_all(&other_dir)?;
    let sdl = write_note_sdl(tempdir.path())?;
    let sdl = sdl.to_str().context("utf-8 SDL path")?;
    run_init_json(&other_dir, &["--node-name", "cli-document-other"])?;
    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            "cli-document-served",
            "--inference-url",
            "http://127.0.0.1:9/v1",
            "--model-name",
            "m",
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let port = allocate_port()?;
    let graphql = graphql_url(port);
    let mut serve = spawn_server(&home_dir, port)?;
    wait_for_port(port, &mut serve)?;
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;
    apply_note_schema(&home_dir, &graphql, sdl)?;

    let note_id = format!("note-{}", Uuid::new_v4().simple());
    let fields = serde_json::json!({
        "note_id": note_id,
        "objective": "must not be written",
        "status": "paused",
    })
    .to_string();
    let refusal = run_cli_failure_stderr(
        &other_dir,
        &[
            "utils",
            "data",
            "document",
            "create",
            "CliDocumentNote",
            "--schema",
            sdl,
            "--graphql",
            &graphql,
            "--json",
            &fields,
        ],
    )?;

    // A User the Node has not admitted is refused by node access control,
    // before or at the signed create.
    assert!(
        refusal.contains("not authorized to perform operation")
            || refusal.contains("401 Unauthorized"),
        "{refusal}"
    );

    let rows = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "query",
            "--graphql",
            &graphql,
            "--collection",
            "CliDocumentNote",
            "--field",
            "_docID",
            "--filter",
            &format!(r#"{{"note_id":{{"_eq":"{note_id}"}}}}"#),
        ],
    )?;
    assert_eq!(rows["returned_count"], 0, "{rows}");
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn document_create_resolves_policy_placeholders_via_remote_graphql_node_did() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    let other_gents_home = tempdir.path().join("other-gents-home");
    fs::create_dir_all(&home_dir)?;
    fs::create_dir_all(&other_gents_home)?;
    let other_gents_home_str = other_gents_home.to_str().context("utf-8 other home path")?;

    let agent_name = format!("cli-document-policy-{}", Uuid::new_v4().simple());
    let init = run_init_json(
        &home_dir,
        &[
            "--node-name",
            &agent_name,
            "--inference-url",
            "http://127.0.0.1:9/v1",
            "--model-name",
            "m",
        ],
    )?;
    let node_did = node_did_from_init(&init)?;
    let other_init = run_init_json(
        &home_dir,
        &[
            "--home",
            other_gents_home_str,
            "--node-name",
            &format!("other-{}", Uuid::new_v4().simple()),
            "--inference-url",
            "http://127.0.0.1:9/v1",
            "--model-name",
            "m",
        ],
    )?;
    let other_node_did = node_did_from_init(&other_init)?;
    assert_ne!(other_node_did, node_did);

    let pack_root = tempdir.path().join("policy-pack");
    fs::create_dir_all(pack_root.join("policies"))?;
    fs::create_dir_all(pack_root.join("schemas"))?;
    let policy_json = serde_json::json!({
        "name": "CliDocumentPolicy",
        "resources": [
            {
                "name": "note",
                "relations": [
                    { "name": "reader", "types": ["actor"] }
                ],
                "permissions": [
                    { "name": "read", "relations": ["reader"] },
                    { "name": "update", "relations": [] },
                    { "name": "delete", "relations": [] }
                ]
            }
        ]
    })
    .to_string();
    let policy_path = pack_root.join("policies/note_policy.json");
    fs::write(&policy_path, &policy_json)?;
    let sdl_path = pack_root.join("schemas/cli_policy_note.graphql");
    fs::write(
        &sdl_path,
        "type CliPolicyNote @policy(id: \"$CliDocumentPolicy\", resource: \"note\") {\n    note_id: String\n}\n",
    )?;
    fs::write(pack_root.join("README.md"), "# CLI Policy Pack\n")?;
    fs::write(
        pack_root.join("pack_config.json"),
        serde_json::json!({
            "tools": [{
                "tools_id": "cli-policy-tools",
                "node_did": "${GENTS_PACK_NODE_DID}",
                "display_name": "CLI Policy Tools"
            }]
        })
        .to_string(),
    )?;
    fs::write(
        pack_root.join("manifest.json"),
        serde_json::json!({
            "manifest_version": 1,
            "name": "cli_policy_pack",
            "namespace": "local",
            "version": "1.0.0",
            "description": "CLI document policy integration test pack",
            "authors": ["Test"],
            "assets": [
                "README.md",
                "pack_config.json",
                "schemas/cli_policy_note.graphql",
                "policies/note_policy.json"
            ],
            "dependencies": [],
            "config": "pack_config.json",
            "schemas": ["schemas/cli_policy_note.graphql"],
            "policies": ["policies/note_policy.json"]
        })
        .to_string(),
    )?;
    let (pack_bytes, _) = gents_pack::pack::archive::pack_dir(&pack_root)?;
    let pack_archive = tempdir.path().join("cli-policy-pack.pack");
    fs::write(&pack_archive, pack_bytes)?;
    let pack_archive_str = pack_archive.to_str().context("utf-8 pack archive path")?;

    let installed = run_cli_json(&home_dir, &["config", "pack", "install", pack_archive_str])?;
    let registered_policies = installed["schemas"]["registered_policies"]
        .as_array()
        .context("pack install must report schemas.registered_policies")?;
    assert!(
        registered_policies.iter().any(|entry| {
            entry["pack"] == "local/cli_policy_pack"
                && entry["name"] == "CliDocumentPolicy"
                && entry["id"].as_str().is_some_and(|id| !id.is_empty())
        }),
        "expected CliDocumentPolicy in pack install schemas.registered_policies: {installed}"
    );

    let (_serve, port, _) =
        spawn_server_with_ready_json_recovering(&home_dir, allocate_port()?, &[], &[])?;
    let graphql = graphql_url(port);
    wait_for_runtime_ready(&graphql, &node_did, Duration::from_secs(30)).await?;

    let remote_access = gents_store::config_client::ConfigAccess::Graphql(
        crate::support::graphql::served_endpoint(&graphql),
    );
    let resolved_owner = gents_client_ops::access::resolve_target_node_did(
        None,
        Some(gents_client_ops::args::ManifestNodeDidBindingArg::Live),
        Some(&other_gents_home),
        Some(&graphql),
        Some(&remote_access),
    )
    .await?;
    assert_eq!(resolved_owner, node_did);
    let parsed_policy: gents_store::identity::ApplicationPolicy =
        serde_json::from_str(&policy_json)?;
    let vera_id_for_remote = parsed_policy.deterministic_policy_id_for(
        gents_store::local::document_acp::DocumentAcp::Vera,
        Some(&resolved_owner),
    )?;
    let vera_id_for_other = parsed_policy.deterministic_policy_id_for(
        gents_store::local::document_acp::DocumentAcp::Vera,
        Some(&other_node_did),
    )?;
    assert_ne!(vera_id_for_remote, vera_id_for_other);

    let sdl = sdl_path.to_str().context("utf-8 SDL path")?;
    let policy = policy_path.to_str().context("utf-8 policy path")?;
    let note_id = format!("policy-note-{}", Uuid::new_v4().simple());
    let created = run_cli_json(
        &home_dir,
        &[
            "utils",
            "data",
            "document",
            "create",
            "CliPolicyNote",
            "--home",
            other_gents_home_str,
            "--schema",
            sdl,
            "--policy",
            policy,
            "--graphql",
            &graphql,
            "--json",
            &serde_json::json!({ "note_id": note_id }).to_string(),
        ],
    )?;
    assert_eq!(created["collection"], "CliPolicyNote");
    assert!(created["doc_id"].as_str().is_some_and(|id| !id.is_empty()));

    Ok(())
}
