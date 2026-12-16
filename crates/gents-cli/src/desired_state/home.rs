use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_service::args::ToolCeilingArg;
use gents_service::state::StoredInitConfig;
use serde::{Deserialize, Serialize};

const HOME_SETTINGS_FILE: &str = "home.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HomeSettings {
    pub(crate) tool_ceiling: ToolCeilingArg,
    pub(crate) tool_root: Option<String>,
}

pub(crate) struct HomeSettingsUpdate {
    home: PathBuf,
    config: StoredInitConfig,
}

pub(crate) fn home_settings_for_export(home: &Path, node_did: &str) -> Result<HomeSettings> {
    let config = gents_service::home_state::read_init_config(home)?.with_context(|| {
        format!(
            "config export cannot include home tool settings: home {} has no init.json; initialize it or pass --home",
            home.display()
        )
    })?;
    anyhow::ensure!(
        config.node_did == node_did,
        "config export targets node {node_did}, but home {} belongs to node {}; pass the target node's home with --home",
        home.display(),
        config.node_did
    );
    Ok(HomeSettings {
        tool_ceiling: config.tool_ceiling,
        tool_root: config.tool_root,
    })
}

pub(crate) fn write_home_settings(root: &Path, settings: &HomeSettings) -> Result<()> {
    let path = root.join(HOME_SETTINGS_FILE);
    let mut bytes = serde_json::to_vec_pretty(settings)?;
    bytes.push(b'\n');
    fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))
}

fn load_home_settings(root: &Path) -> Result<Option<HomeSettings>> {
    let path = root.join(HOME_SETTINGS_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .with_context(|| format!("invalid JSON in {}", path.display()))
}

pub(crate) fn prepare_home_settings_update(
    root: &Path,
    home: &Path,
    target_node_did: &str,
) -> Result<Option<HomeSettingsUpdate>> {
    let settings = load_home_settings(root)?.with_context(|| {
        format!(
            "manifest root {} is missing {}, which carries tool_ceiling and tool_root; re-export it with `gents config export`",
            root.display(),
            HOME_SETTINGS_FILE
        )
    })?;
    let mut config = gents_service::home_state::read_init_config(home)?.with_context(|| {
        format!(
            "manifest root {} carries home settings, but home {} has no init.json",
            root.display(),
            home.display()
        )
    })?;
    anyhow::ensure!(
        config.node_did == target_node_did,
        "manifest root {} carries home settings for node {}, but local home {} belongs to node {}; apply them on the target node's host or remove {}",
        root.display(),
        target_node_did,
        home.display(),
        config.node_did,
        HOME_SETTINGS_FILE
    );
    if config.tool_ceiling == settings.tool_ceiling && config.tool_root == settings.tool_root {
        return Ok(None);
    }
    config.tool_ceiling = settings.tool_ceiling;
    config.tool_root = settings.tool_root;
    Ok(Some(HomeSettingsUpdate {
        home: home.to_path_buf(),
        config,
    }))
}

pub(crate) fn write_home_settings_update(update: HomeSettingsUpdate) -> Result<()> {
    gents_service::home_state::write_init_config(&update.home, &update.config)
}
