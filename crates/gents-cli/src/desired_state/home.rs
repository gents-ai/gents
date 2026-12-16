use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use gents_service::args::{ToolCeilingArg, ToolPackageArg};
use gents_service::state::StoredInitConfig;
use gents_store::config_client::ConfigAccess;
use serde::{Deserialize, Serialize};

use super::DesiredStateManifest;

pub(crate) const HOME_CONFIG_FILE_NAME: &str = "home.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ExportedToolCeiling {
    #[serde(alias = "MetaOnly")]
    MetaOnly,
    #[serde(alias = "Readonly")]
    Readonly,
    #[serde(alias = "Readwrite")]
    Readwrite,
}

impl From<ToolCeilingArg> for ExportedToolCeiling {
    fn from(value: ToolCeilingArg) -> Self {
        match value {
            ToolCeilingArg::MetaOnly => Self::MetaOnly,
            ToolCeilingArg::Readonly => Self::Readonly,
            ToolCeilingArg::Readwrite => Self::Readwrite,
        }
    }
}

impl From<ExportedToolCeiling> for ToolCeilingArg {
    fn from(value: ExportedToolCeiling) -> Self {
        match value {
            ExportedToolCeiling::MetaOnly => Self::MetaOnly,
            ExportedToolCeiling::Readonly => Self::Readonly,
            ExportedToolCeiling::Readwrite => Self::Readwrite,
        }
    }
}

/// Home-level host tool settings from `init.json` that travel beside
/// `pack_config.json` in a `gents config export` manifest root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportedHomeConfig {
    pub(crate) tool_ceiling: ExportedToolCeiling,
    pub(crate) tool_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct HomeConfigApplyReport {
    pub(crate) tool_ceiling: ExportedToolCeiling,
    pub(crate) tool_root: Option<String>,
    pub(crate) changed: bool,
}

impl ExportedHomeConfig {
    pub(crate) fn from_init(init: &StoredInitConfig) -> Self {
        Self {
            tool_ceiling: init.tool_ceiling.into(),
            tool_root: init.tool_root.clone(),
        }
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if let Some(root) = self.tool_root.as_deref() {
            anyhow::ensure!(
                !root.trim().is_empty(),
                "{HOME_CONFIG_FILE_NAME}: tool_root cannot be blank"
            );
            anyhow::ensure!(
                Path::new(root).is_absolute(),
                "{HOME_CONFIG_FILE_NAME}: tool_root must be an absolute path, got {root:?}"
            );
        }
        gents_host::tool_ceiling::host_tool_ceiling(
            self.tool_ceiling.into(),
            self.tool_root.as_deref().map(Path::new),
        )
        .with_context(|| format!("invalid host tool ceiling in {HOME_CONFIG_FILE_NAME}"))?;
        Ok(())
    }
}

pub(crate) fn write_exported_home_config(root: &Path, config: &ExportedHomeConfig) -> Result<()> {
    config.validate()?;
    let mut bytes = serde_json::to_vec_pretty(config)?;
    bytes.push(b'\n');
    let path = root.join(HOME_CONFIG_FILE_NAME);
    fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

pub(crate) fn read_exported_home_config(root: &Path) -> Result<Option<ExportedHomeConfig>> {
    let path = root.join(HOME_CONFIG_FILE_NAME);
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let config: ExportedHomeConfig = serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid JSON in {}", path.display()))?;
    config.validate()?;
    Ok(Some(config))
}

pub(crate) async fn apply_exported_home_config(
    home: &Path,
    target_node_did: &str,
    access: &ConfigAccess,
    manifest: &DesiredStateManifest,
    exported: &ExportedHomeConfig,
) -> Result<HomeConfigApplyReport> {
    exported.validate()?;
    let ceiling: ToolCeilingArg = exported.tool_ceiling.into();
    let Some(mut init) = gents_service::home_state::read_init_config(home)? else {
        anyhow::bail!(
            "manifest carries home tool_ceiling/tool_root in {HOME_CONFIG_FILE_NAME}, \
             but {} has no init.json; run `gents config apply --home <node-home>` against an initialized home",
            home.display()
        );
    };
    anyhow::ensure!(
        init.node_did == target_node_did,
        "manifest carries home tool_ceiling/tool_root in {HOME_CONFIG_FILE_NAME}, \
         but {} belongs to node {}, not {target_node_did}; run `gents config apply --home <node-home>` against that node's home",
        home.display(),
        init.node_did,
    );
    let changed = init.tool_ceiling != ceiling || init.tool_root != exported.tool_root;
    if changed {
        init.tool_ceiling = ceiling;
        init.tool_root = exported.tool_root.clone();
        init.tool_package = reconciled_tool_package(init.tool_package, ceiling);
        gents_service::home_state::write_init_config(home, &init)?;
    }

    if ceiling != ToolCeilingArg::MetaOnly {
        if let Some(raw_root) = exported.tool_root.as_deref() {
            let published_root = published_tool_root_path(raw_root)?;
            let readers = host_tool_reader_agents(manifest, &published_root)?;
            let created =
                gents_session::surface_root::root_publication::ensure_workspace_root_if_absent_with_readers(
                    access,
                    target_node_did,
                    &published_root,
                    Some("Default workspace"),
                    &readers,
                )
                .await
                .with_context(|| {
                    format!("publishing imported workspace root {published_root:?}")
                })?;
            if created.is_none() {
                for agent_did in &readers {
                    gents_session::surface_root::root_publication::grant_workspace_root_reader(
                        access,
                        &published_root,
                        agent_did,
                    )
                    .await
                    .with_context(|| {
                        format!(
                            "granting imported agent {agent_did:?} reader on workspace root {published_root:?}"
                        )
                    })?;
                }
            }
        }
    }

    Ok(HomeConfigApplyReport {
        tool_ceiling: exported.tool_ceiling,
        tool_root: exported.tool_root.clone(),
        changed,
    })
}

fn reconciled_tool_package(
    current: Option<ToolPackageArg>,
    ceiling: ToolCeilingArg,
) -> Option<ToolPackageArg> {
    match ceiling {
        ToolCeilingArg::MetaOnly => match current {
            Some(ToolPackageArg::Minimal | ToolPackageArg::Introspection) => current,
            _ => Some(ToolPackageArg::Minimal),
        },
        ToolCeilingArg::Readonly => Some(ToolPackageArg::Readonly),
        ToolCeilingArg::Readwrite => match current {
            Some(ToolPackageArg::Write | ToolPackageArg::Yolo) => current,
            _ => Some(ToolPackageArg::Write),
        },
    }
}

fn published_tool_root_path(raw_root: &str) -> Result<String> {
    let path = Path::new(raw_root);
    if path.exists() {
        let resolved =
            gents_session::workspace::root_resolution::resolve_configured_tool_root(path)?;
        return Ok(resolved.to_string_lossy().into_owned());
    }
    Ok(gents_protocol::operations::workspace_root::normalize_root_path(raw_root)?)
}

fn host_tool_reader_agents(
    manifest: &DesiredStateManifest,
    published_root: &str,
) -> Result<Vec<String>> {
    let published_path = Path::new(published_root);
    let mut readers = BTreeSet::new();
    for agent in &manifest.agents {
        if !agent.enabled {
            continue;
        }
        let Some(context_id) = agent.context_id.as_deref() else {
            continue;
        };
        let Some(context) = manifest
            .contexts
            .iter()
            .find(|ctx| ctx.context_id == context_id)
        else {
            continue;
        };
        let Some(tools_id) = context.tools_id.as_deref() else {
            continue;
        };
        let Some(tools) = manifest.tools.iter().find(|t| t.tools_id == tools_id) else {
            continue;
        };
        let selection = gents_session::surface_root::ResolvedToolSelection::from_document(tools)?;
        if !selection.requires_filesystem_root() {
            continue;
        }
        let covered = match tools.host.as_ref().and_then(|host| host.root.as_deref()) {
            None => true,
            Some(agent_root) => {
                let candidate = Path::new(agent_root);
                if candidate.exists() && published_path.exists() {
                    matches!(
                        gents_session::workspace::root_resolution::resolve_admitted_tool_root(
                            candidate,
                            [published_path],
                        ),
                        Ok(gents_session::workspace::root_resolution::RootAdmission::Admitted(_))
                    )
                } else {
                    gents_protocol::operations::workspace_root::normalize_root_path(agent_root)
                        .ok()
                        .is_some_and(|norm| Path::new(&norm).starts_with(published_path))
                }
            }
        };
        if covered {
            readers.insert(agent.agent_did.clone());
        }
    }
    Ok(readers.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_home_config_round_trips_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let exported = ExportedHomeConfig {
            tool_ceiling: ExportedToolCeiling::Readwrite,
            tool_root: Some("/tmp/workspace".to_owned()),
        };
        write_exported_home_config(dir.path(), &exported).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(HOME_CONFIG_FILE_NAME)).unwrap())
                .unwrap();
        assert_eq!(raw["tool_ceiling"], "readwrite");
        assert_eq!(raw["tool_root"], "/tmp/workspace");
        assert_eq!(
            read_exported_home_config(dir.path()).unwrap(),
            Some(exported)
        );

        let missing_root = ExportedHomeConfig {
            tool_ceiling: ExportedToolCeiling::Readwrite,
            tool_root: None,
        };
        assert!(missing_root.validate().is_err());

        let relative_root = ExportedHomeConfig {
            tool_ceiling: ExportedToolCeiling::Readonly,
            tool_root: Some("relative/path".to_owned()),
        };
        assert!(relative_root.validate().is_err());
    }
}
