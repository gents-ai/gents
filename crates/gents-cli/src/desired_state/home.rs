use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use gents_service::args::ToolCeilingArg;
use gents_service::state::StoredInitConfig;
use gents_store::config_client::ConfigAccess;
use serde::{Deserialize, Serialize};

use super::DesiredStateManifest;

pub(crate) const HOME_CONFIG_FILE_NAME: &str = "home.json";

/// Home-level host tool settings from `init.json` that travel beside
/// `pack_config.json` in a `gents config export` manifest root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportedHomeConfig {
    pub(crate) tool_ceiling: ToolCeilingArg,
    pub(crate) tool_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct HomeConfigApplyReport {
    pub(crate) tool_ceiling: ToolCeilingArg,
    pub(crate) tool_root: Option<String>,
    pub(crate) changed: bool,
}

pub(crate) struct PreparedHomeConfig {
    init: StoredInitConfig,
    tool_ceiling: ToolCeilingArg,
    tool_root: Option<String>,
    published_root: Option<String>,
    changed: bool,
}

impl ExportedHomeConfig {
    pub(crate) fn from_init(init: &StoredInitConfig) -> Self {
        Self {
            tool_ceiling: init.tool_ceiling,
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
            self.tool_ceiling,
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

/// Validates target home ownership, served-state lock, and imported `tool_root`
/// existence before any schema or configuration document is committed.
pub(crate) fn prepare_exported_home_config(
    home: &Path,
    target_node_did: &str,
    access: &ConfigAccess,
    exported: &ExportedHomeConfig,
) -> Result<PreparedHomeConfig> {
    let Some(init) = gents_service::home_state::read_init_config(home)? else {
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
    let published_root = if exported.tool_ceiling != ToolCeilingArg::MetaOnly {
        exported
            .tool_root
            .as_deref()
            .map(|raw_root| {
                let resolved =
                    gents_session::workspace::root_resolution::resolve_configured_tool_root(
                        Path::new(raw_root),
                    )
                    .with_context(|| {
                        format!(
                            "{HOME_CONFIG_FILE_NAME}: imported tool_root {raw_root:?} cannot be resolved; create the directory or update {HOME_CONFIG_FILE_NAME} before running `gents config apply`"
                        )
                    })?;
                anyhow::ensure!(
                    resolved.is_dir(),
                    "{HOME_CONFIG_FILE_NAME}: imported tool_root {raw_root:?} does not exist or is not a directory; create the directory or update {HOME_CONFIG_FILE_NAME} before running `gents config apply`"
                );
                Ok::<_, anyhow::Error>(resolved.to_string_lossy().into_owned())
            })
            .transpose()?
    } else {
        None
    };
    let effective_root = published_root
        .clone()
        .or_else(|| exported.tool_root.clone());
    let changed = init.tool_ceiling != exported.tool_ceiling || init.tool_root != effective_root;
    if changed && access.local_node().is_none() {
        anyhow::bail!(
            "cannot update tool_ceiling/tool_root in {} while {} is being served (or via --graphql); \
             stop the node first, re-run `gents config apply --home {}`, then restart it",
            HOME_CONFIG_FILE_NAME,
            home.display(),
            home.display(),
        );
    }
    Ok(PreparedHomeConfig {
        init,
        tool_ceiling: exported.tool_ceiling,
        tool_root: effective_root,
        published_root,
        changed,
    })
}

pub(crate) async fn commit_prepared_home_config(
    home: &Path,
    target_node_did: &str,
    access: &ConfigAccess,
    manifest: &DesiredStateManifest,
    mut prepared: PreparedHomeConfig,
) -> Result<HomeConfigApplyReport> {
    if prepared.changed {
        prepared.init.tool_ceiling = prepared.tool_ceiling;
        prepared.init.tool_root = prepared.tool_root.clone();
        gents_service::home_state::write_init_config(home, &prepared.init)?;
    }

    if let Some(published_root) = prepared.published_root.as_deref() {
        gents_session::surface_root::root_publication::ensure_workspace_root_if_absent_with_readers(
            access,
            target_node_did,
            published_root,
            Some("Default workspace"),
            &[],
        )
        .await
        .with_context(|| format!("publishing imported workspace root {published_root:?}"))?;

        let existing_readers =
            match gents_session::surface_root::root_publication::show_workspace_root_with_readers(
                access,
                published_root,
            )
            .await
            .with_context(|| format!("reading workspace root readers for {published_root:?}"))?
            .readers
            {
                gents_protocol::operations::workspace_root::WorkspaceRootReaders::Known {
                    agents,
                } => Some(agents.into_iter().collect::<rapidhash::RapidHashSet<_>>()),
                gents_protocol::operations::workspace_root::WorkspaceRootReaders::Unknown {
                    ..
                } => None,
            };

        for agent in manifest.agents.iter().filter(|agent| agent.enabled) {
            if existing_readers
                .as_ref()
                .is_some_and(|readers| readers.contains(&agent.agent_did))
            {
                continue;
            }
            let needs_reader = match gents_session::surface_root::agent_tool_root_reader(
                access,
                target_node_did,
                &agent.agent_did,
            )
            .await?
            {
                gents_session::surface_root::ToolRootReader::Published(root) => {
                    root == published_root
                }
                gents_session::surface_root::ToolRootReader::Unpublished(_) => false,
                gents_session::surface_root::ToolRootReader::NotNeeded => {
                    agent_uses_rootless_host_tools(manifest, agent)?
                }
            };
            if needs_reader {
                gents_session::surface_root::root_publication::grant_workspace_root_reader(
                    access,
                    published_root,
                    &agent.agent_did,
                )
                .await
                .with_context(|| {
                    format!(
                        "granting imported agent {:?} reader on workspace root {published_root:?}",
                        agent.agent_did
                    )
                })?;
            }
        }
    }

    Ok(HomeConfigApplyReport {
        tool_ceiling: prepared.tool_ceiling,
        tool_root: prepared.tool_root,
        changed: prepared.changed,
    })
}

fn agent_uses_rootless_host_tools(
    manifest: &DesiredStateManifest,
    agent: &gents_documents::Agent,
) -> Result<bool> {
    let Some(context_id) = agent.context_id.as_deref() else {
        return Ok(false);
    };
    let Some(tools_id) = manifest
        .contexts
        .iter()
        .find(|ctx| ctx.context_id == context_id)
        .and_then(|ctx| ctx.tools_id.as_deref())
    else {
        return Ok(false);
    };
    let Some(tools) = manifest.tools.iter().find(|t| t.tools_id == tools_id) else {
        return Ok(false);
    };
    let has_explicit_root = tools
        .host
        .as_ref()
        .and_then(|h| h.root.as_deref())
        .is_some();
    if has_explicit_root {
        return Ok(false);
    }
    Ok(
        gents_session::surface_root::ResolvedToolSelection::from_document(tools)?
            .requires_filesystem_root(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_home_config_round_trips_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let exported = ExportedHomeConfig {
            tool_ceiling: ToolCeilingArg::Readwrite,
            tool_root: Some("/tmp/workspace".to_owned()),
        };
        write_exported_home_config(dir.path(), &exported).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join(HOME_CONFIG_FILE_NAME)).unwrap())
                .unwrap();
        assert_eq!(raw["tool_ceiling"], "Readwrite");
        assert_eq!(raw["tool_root"], "/tmp/workspace");
        assert_eq!(
            read_exported_home_config(dir.path()).unwrap(),
            Some(exported)
        );

        let missing_root = ExportedHomeConfig {
            tool_ceiling: ToolCeilingArg::Readwrite,
            tool_root: None,
        };
        assert!(missing_root.validate().is_err());

        let relative_root = ExportedHomeConfig {
            tool_ceiling: ToolCeilingArg::Readonly,
            tool_root: Some("relative/path".to_owned()),
        };
        assert!(relative_root.validate().is_err());
    }
}
