use crate::support::*;

use std::fs;

use anyhow::Result;
use uuid::Uuid;

#[nuclei::test(threads = 2)]
async fn config_export_writes_one_canonical_bundle() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let home = tempdir.path().join("home");
    let root = tempdir.path().join("export");
    fs::create_dir_all(&home)?;
    let model = format!("export-model-{}", Uuid::new_v4().simple());
    let endpoint =
        gents_inference::test_support::scripted_backend::ScriptedBackend::builder(&model)
            .unscripted(gents_inference::test_support::scripted_backend::Unscripted::Hold)
            .start()?;
    let init = run_init_json(
        &home,
        &[
            "--node-name",
            "export-agent",
            "--model-name",
            &model,
            "--inference-url",
            endpoint.endpoint(),
        ],
    )?;
    let owner = node_did_from_init(&init)?;

    run_cli_text(
        &home,
        &["config", "export", "--root", root.to_str().unwrap()],
    )?;
    let config = read_json_file(&root.join("pack_config.json"))?;
    assert_eq!(config["node"]["node_did"], owner);
    assert_eq!(config["contexts"].as_array().map(Vec::len), Some(1));
    assert_eq!(config["tools"].as_array().map(Vec::len), Some(2));
    assert!(config.get("format").is_none());
    assert!(config.get("exported_at").is_none());
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn config_export_apply_round_trips_canonical_context_documents() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let home = tempdir.path().join("home");
    let root = tempdir.path().join("export");
    fs::create_dir_all(&home)?;
    run_init_json(&home, &["--node-name", "roundtrip-agent"])?;
    run_cli_text(
        &home,
        &["config", "export", "--root", root.to_str().unwrap()],
    )?;

    let path = root.join("pack_config.json");
    let mut config = read_json_file(&path)?;
    config["contexts"][0]["system_prompt"] = serde_json::json!("Round-trip canonical context.");
    write_json_file(&path, &config)?;

    let applied = run_cli_json(
        &home,
        &["config", "apply", "--root", root.to_str().unwrap()],
    )?;
    assert_eq!(applied["applied"]["contexts"], 1);

    let second = tempdir.path().join("reexport");
    run_cli_text(
        &home,
        &["config", "export", "--root", second.to_str().unwrap()],
    )?;
    let exported = read_json_file(&second.join("pack_config.json"))?;
    let prompt_path = exported["contexts"][0]["system_prompt"]
        .as_str()
        .expect("exported context prompt path");
    assert_eq!(
        fs::read_to_string(second.join(prompt_path.trim_start_matches("./")))?,
        "Round-trip canonical context."
    );
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn config_export_and_apply_preserve_tool_ceiling_and_tool_root_on_new_home() -> Result<()> {
    let tempdir = tempfile::tempdir()?;
    let source_home = tempdir.path().join("source-home");
    let target_home = tempdir.path().join("target-home");
    let workspace_root = tempdir.path().join("project-root");
    let export_dir = tempdir.path().join("export");
    fs::create_dir_all(&source_home)?;
    fs::create_dir_all(&target_home)?;
    fs::create_dir_all(&workspace_root)?;
    let canonical_workspace =
        gents_session::workspace::root_resolution::resolve_configured_tool_root(&workspace_root)?
            .to_string_lossy()
            .into_owned();

    let source_init = run_init_json(
        &source_home,
        &[
            "--node-name",
            "source-node",
            "--write",
            "--tool-root",
            &canonical_workspace,
        ],
    )?;
    assert_eq!(source_init["tool_ceiling"], "readwrite");
    assert_eq!(source_init["tool_root"], canonical_workspace);

    run_cli_text(
        &source_home,
        &["config", "export", "--root", export_dir.to_str().unwrap()],
    )?;
    let exported_home = read_json_file(&export_dir.join("home.json"))?;
    assert_eq!(exported_home["tool_ceiling"], "Readwrite");
    assert_eq!(exported_home["tool_root"], canonical_workspace);

    let other_root = tempdir.path().join("other-root");
    fs::create_dir_all(&other_root)?;
    let target_init = run_init_json(
        &target_home,
        &[
            "--node-name",
            "target-node",
            "--tool-root",
            other_root.to_str().unwrap(),
        ],
    )?;
    assert_eq!(target_init["tool_ceiling"], "readonly");

    let missing_root = tempdir.path().join("does-not-exist");
    let bad_export = tempdir.path().join("bad-export");
    fs::create_dir_all(&bad_export)?;
    for entry in fs::read_dir(&export_dir)? {
        let entry = entry?;
        let dest = bad_export.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    write_json_file(
        &bad_export.join("home.json"),
        &serde_json::json!({
            "tool_ceiling": "Readwrite",
            "tool_root": missing_root.to_string_lossy(),
        }),
    )?;
    let missing_stderr = run_cli_failure_stderr(
        &target_home,
        &[
            "config",
            "apply",
            "--root",
            bad_export.to_str().unwrap(),
            "--bind-node-did",
            "home",
            "--force-rebind-concrete-did",
        ],
    )?;
    assert!(
        missing_stderr.contains(&missing_root.to_string_lossy().to_string()),
        "missing imported tool_root must be refused naming the path: {missing_stderr}"
    );

    let applied = run_cli_json(
        &target_home,
        &[
            "config",
            "apply",
            "--root",
            export_dir.to_str().unwrap(),
            "--bind-node-did",
            "home",
            "--force-rebind-concrete-did",
        ],
    )?;
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(applied["home"]["tool_ceiling"], "Readwrite", "{applied}");
    assert_eq!(
        applied["home"]["tool_root"], canonical_workspace,
        "{applied}"
    );
    assert_eq!(applied["home"]["changed"], true, "{applied}");

    let target_gents_home = target_init["home"].as_str().expect("target init home path");
    let stored =
        gents_service::home_state::read_init_config(std::path::Path::new(target_gents_home))?
            .expect("target home init.json");
    assert_eq!(
        stored.tool_ceiling,
        gents_service::args::ToolCeilingArg::Readwrite
    );
    assert_eq!(
        stored.tool_root.as_deref(),
        Some(canonical_workspace.as_str())
    );

    let roots = run_cli_json(
        &target_home,
        &["config", "workspace-root", "list", "--output", "json"],
    )?;
    let published_root = roots["items"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["root_path"] == canonical_workspace)
        .expect("imported tool_root must be published as a WorkspaceRoot");
    assert!(
        !published_root["readers"]["agents"]
            .as_array()
            .expect("readers.agents")
            .is_empty(),
        "imported agent must be granted reader on the imported tool_root: {published_root}"
    );
    Ok(())
}

fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let dest = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}
