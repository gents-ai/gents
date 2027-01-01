use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};

pub(super) fn seed_runner_node_home(
    node_home: &Path,
    node_name: &str,
    node_did: &str,
    default_agent_did: &str,
    operator_graphql: &str,
    peer_id: &str,
    listen_address: &str,
) -> Result<()> {
    std::fs::create_dir_all(node_home)?;
    std::fs::write(
        node_home.join("init.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "home": node_home,
            "node_name": node_name,
            "node_did": node_did,
            "key_path": node_home.join("node.key"),
            "identity_backend": "file",
        }))?,
    )?;
    std::fs::write(
        node_home.join("runtime.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "home": node_home,
            "graphql": operator_graphql,
            "node_name": node_name,
            "node_did": node_did,
            "default_agent_did": default_agent_did,
            "p2p_transport": "pinc",
            "p2p_peer_id": peer_id,
            "p2p_listen_addresses": [listen_address],
        }))?,
    )?;
    Ok(())
}

pub(super) fn seed_repo_workspace(tool_root: &Path) -> Result<()> {
    let repo_root = workspace_repo_root()?;
    let workspace_root = tool_root.join("workspace");
    std::fs::create_dir_all(&workspace_root)
        .with_context(|| format!("creating seeded workspace {}", workspace_root.display()))?;
    copy_repo_tree(&repo_root, &workspace_root)?;
    Ok(())
}

/// The checkout around the working directory: Cargo and nextest run a test in
/// its package directory, and the runner's harness starts it in the
/// repository root.
fn workspace_repo_root() -> Result<PathBuf> {
    let directory = std::env::current_dir().context("reading the working directory")?;
    directory
        .ancestors()
        .find(|root| {
            root.join("apps/gents-desktop/src-tauri/Cargo.toml")
                .is_file()
        })
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            anyhow!(
                "{} is not inside the repository; start the live-fixture runner from its checkout",
                directory.display()
            )
        })
}

fn copy_repo_tree(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("creating {}", dst.display()))?;
    for entry in std::fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let entry = entry?;
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if should_skip_workspace_entry(&file_name) {
            continue;
        }
        let source_path = entry.path();
        let target_path = dst.join(file_name.as_ref());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_repo_tree(&source_path, &target_path)?;
        } else if file_type.is_file() {
            if let Some(parent) = target_path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            std::fs::copy(&source_path, &target_path).with_context(|| {
                format!(
                    "copying {} -> {}",
                    source_path.display(),
                    target_path.display()
                )
            })?;
        }
    }
    Ok(())
}

fn should_skip_workspace_entry(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".gents"
            | ".lake"
            | "target"
            | "node_modules"
            | "test-results"
            | "playwright-report"
            | ".next"
            | ".turbo"
            | "dist"
            | "build"
            | ".direnv"
    ) || name == ".env"
        || name.starts_with(".env.")
}
