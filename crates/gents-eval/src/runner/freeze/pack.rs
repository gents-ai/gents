use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use super::{refused, CellRequest, CellSource, FrozenCell, RunRequest};
use crate::runner::executor::Isolation;
use crate::{CellSpec, SubjectRef};
use gents_documents::{BashMode, BashTools, PackConfig};
use gents_loop::tool_policy::CommandExecutionMode;
use gents_pack::pack::{declared_paths, digest_declared_assets, PackInstallOptions, PackManifest};
use gents_session::workspace::sandbox::workspace_write_sandbox_enforced;

pub(crate) struct LoadedPack {
    pub(crate) digest: String,
    pub(crate) config: PackConfig,
    pub(crate) authored: gents_pack::pack::AuthoredPackConfig,
    pub(crate) manifest: PackManifest,
    pub(crate) files: BTreeMap<String, Vec<u8>>,
}

/// Shared environment lookup for eval pack materialization, baseline checks,
/// and trial installation so harness-private variables never interpolate into
/// subject documents.
pub(crate) fn eval_pack_env_var(name: &str) -> Option<String> {
    (!name.starts_with("GENTS_EVAL_") && name != "GENTS_IMAGE_COMMIT")
        .then(|| std::env::var(name).ok())
        .flatten()
}

pub(crate) fn load_pack(source: &CellSource, owner: &str) -> Result<LoadedPack> {
    let options = PackInstallOptions {
        node_did: owner.to_owned(),
    };
    let CellSource::Directory(root) = source;
    let manifest: PackManifest = serde_json::from_slice(
        &std::fs::read(root.join("manifest.json"))
            .with_context(|| format!("reading {}/manifest.json", root.display()))?,
    )
    .context("parsing pack manifest")?;
    let present = copyable_files(root)?;
    let asset = |path: &str| {
        present
            .get(path)
            .with_context(|| format!("pack has no asset {path:?}"))
    };
    for plugin in &manifest.metadata.plugins {
        anyhow::ensure!(
            present.contains_key(&plugin.artifact),
            "plugin {}/{} declares the artifact {:?}, which {} does not hold; build the pack's \
             plugins (`gents config pack build`), or name the pack by coordinate or \
             `.pack` archive, which carries them",
            manifest.metadata.namespace,
            plugin.name,
            plugin.artifact,
            root.display()
        );
    }
    let digest = digest_declared_assets(&manifest, |path| asset(path).map(Vec::as_slice))?;
    let config = gents_pack::pack::load_pack_authoring_config(
        &manifest,
        &options,
        &|path| asset(path).cloned(),
        &eval_pack_env_var,
    )?;
    let files = declared_paths(&manifest)
        .into_iter()
        .map(|path| {
            let bytes = asset(&path)?.clone();
            Ok((path, bytes))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    Ok(LoadedPack {
        digest,
        config: config.documents.clone(),
        authored: config,
        manifest,
        files,
    })
}

fn copyable_files(root: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir)
            .with_context(|| format!("reading pack directory {}", dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            anyhow::ensure!(
                !kind.is_symlink(),
                "pack entry {} is a symlink; a pack carries its own bytes",
                path.display()
            );
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .with_context(|| format!("{} is outside the pack", path.display()))?
                .to_str()
                .with_context(|| format!("pack path {} is not UTF-8", path.display()))?
                .to_owned();
            files.insert(
                relative,
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
            );
        }
    }
    Ok(files)
}

pub(super) struct PreparedCellPack<'a> {
    pub(super) cell: &'a CellRequest,
    pub(super) pack: LoadedPack,
    pub(super) tools_unrestricted_bash: bool,
    pub(super) allows_host_bash: bool,
}

pub(super) async fn prepare_cell_pack<'a>(
    request: &RunRequest,
    cell: &'a CellRequest,
    isolation: Isolation,
    subject_host_bash: bool,
) -> Result<PreparedCellPack<'a>> {
    let pack = load_pack(&cell.source, &request.owner)
        .map_err(|error| refused(format!("cell {:?} pack: {error:#}", cell.cell_id)))?;

    let pack = admit_plugins(pack, isolation)
        .await
        .map_err(|error| refused(format!("cell {:?} pack: {error:#}", cell.cell_id)))?;

    if pack.authored.agent(&cell.agent_slot).is_none() {
        return Err(refused(format!(
            "cell {:?} pack has no agent {:?}",
            cell.cell_id, cell.agent_slot
        )));
    }

    let unrestricted = refuse_host_bash(&pack.config, isolation, subject_host_bash)?;
    let allows_host_bash = host_bash(&pack.config).next().is_some() || subject_host_bash;

    Ok(PreparedCellPack {
        cell,
        pack,
        tools_unrestricted_bash: unrestricted.is_some(),
        allows_host_bash,
    })
}

pub(super) fn finalize_cell(
    prepared: PreparedCellPack<'_>,
    inference: crate::runner::executor::InferenceBinding,
    node_oauth: Option<super::documents::NodeOauthUsage>,
    run_dir: &Path,
) -> (FrozenCell, LoadedPack) {
    let PreparedCellPack {
        cell,
        pack,
        tools_unrestricted_bash,
        allows_host_bash,
    } = prepared;
    (
        FrozenCell {
            spec: CellSpec {
                cell_id: cell.cell_id.clone(),
                label: cell.label.clone(),
                subject: SubjectRef {
                    pack_digest: pack.digest.clone(),
                    agent_slot: cell.agent_slot.clone(),
                },
                inference_profile_id: cell.inference_profile_id.clone(),
            },
            pack_dir: run_dir.join("cells").join(&cell.cell_id).join("pack"),
            inference,
            node_oauth,
            oauth_broker_file: None,
            tools_unrestricted_bash,
            allows_host_bash,
        },
        pack,
    )
}

/// The values a trial installs a subject pack's plugins with: each install
/// variable their grants name, read as the pack's documents read theirs.
pub(crate) fn plugin_variables(manifest: &PackManifest) -> BTreeMap<String, Option<String>> {
    manifest
        .metadata
        .plugins
        .iter()
        .flat_map(gents_pack::plugin::authority::plugin_variable_names)
        .map(|name| {
            let value = eval_pack_env_var(&name);
            (name, value)
        })
        .collect()
}

/// Under [`Isolation::Embedded`] a subject's plugin may hold only its sandbox
/// and the limits it declares: an embedded trial shares this host, so standing
/// files, the network, the environment, subprocesses and a native service
/// would be this host's. Elsewhere the container or process is the boundary
/// and a plugin is granted what it declares. Freezing, resuming and installing
/// a trial all go through here, as they do for [`refuse_host_bash`].
pub(crate) fn refuse_plugin_host_reach(
    manifest: &PackManifest,
    isolation: Isolation,
) -> Result<()> {
    let boundary = match isolation {
        Isolation::Contained => return Ok(()),
        Isolation::Embedded => "an embedded trial",
        Isolation::Process => "an uncontained process trial",
    };
    let variables = plugin_variables(manifest);
    for plugin in &manifest.metadata.plugins {
        if let Some(reach) = gents_pack::plugin::authority::host_reach(plugin, &variables)? {
            anyhow::bail!(
                "plugin {}/{} is granted {reach}; {boundary} shares this host, so a \
                 subject's plugins may hold only their sandbox and its limits. Such a plugin is \
                 for containerized runs only: launch the run inside a container with \
                 --allow-host-bash (GENTS_EVAL_ALLOW_HOST_BASH=1)",
                manifest.metadata.namespace,
                plugin.name
            );
        }
    }
    Ok(())
}

/// Refuses a pack whose plugins `isolation` cannot hold
/// ([`refuse_plugin_host_reach`]) or whose plugin artifact the plugin runtime
/// does not admit with the variables a trial installs it with, which a trial
/// would otherwise meet as a subject that cannot start.
pub(super) async fn admit_plugins(pack: LoadedPack, isolation: Isolation) -> Result<LoadedPack> {
    if pack.manifest.metadata.plugins.is_empty() {
        return Ok(pack);
    }
    refuse_plugin_host_reach(&pack.manifest, isolation)?;
    nuclei::task::spawn_blocking(move || {
        let variables = plugin_variables(&pack.manifest);
        for plugin in &pack.manifest.metadata.plugins {
            let artifact = pack
                .files
                .get(&plugin.artifact)
                .with_context(|| format!("pack has no asset {:?}", plugin.artifact))?;
            gents_pack::plugin::install::admit_with_variables(artifact, plugin, &variables)
                .with_context(|| {
                    format!(
                        "plugin {}/{} artifact {:?} is not a plugin this runtime admits; rebuild \
                         the pack's plugins (`gents config pack build`)",
                        pack.manifest.metadata.namespace, plugin.name, plugin.artifact
                    )
                })?;
        }
        Ok(pack)
    })
    .await
}

/// Under [`Isolation::Embedded`] a trial shares this host, so a pack's host
/// bash holds only where [`embedded_host_bash_admitted`] finds a sandbox to
/// bound it; `ReadOnly` is an argv allowlist with this host's network and no
/// confining root, not a boundary the executor can enforce. Under
/// [`Isolation::Contained`] a grant holds only when the definition's subject
/// also opts in (`host_bash`), both the subject and the launcher having asked
/// for it. Freezing and resuming both go through here, so a run frozen under
/// one executor cannot be resumed into a weaker one and quietly lose the
/// guarantee it was frozen with.
pub(super) fn refuse_host_bash(
    config: &PackConfig,
    isolation: Isolation,
    subject_host_bash: bool,
) -> Result<Option<String>> {
    for (tools_id, bash) in host_bash(config) {
        let grant = format!("tools {tools_id:?} grants host bash (mode {:?})", bash.mode);
        match isolation {
            Isolation::Process => {}
            Isolation::Contained if subject_host_bash => {}
            Isolation::Contained => {
                return Err(refused(format!(
                    "{grant}, but the eval definition's subject does not opt in to host bash \
                     (`subject.host_bash`)"
                )));
            }
            Isolation::Embedded
                if embedded_host_bash_admitted(
                    subject_host_bash,
                    workspace_write_sandbox_enforced(),
                    bash.execution_mode == Some(CommandExecutionMode::WorkspaceWrite),
                ) => {}
            Isolation::Embedded => {
                return Err(refused(format!(
                    "{grant}; an embedded trial shares this host, so its bash needs all of: a \
                     subject that sets `host_bash`, `execution_mode` \"workspace_write\" on the \
                     grant, and a host that enforces that sandbox (this one {}). Any other host \
                     bash is for containerized runs only: launch the run inside a container \
                     with --allow-host-bash (GENTS_EVAL_ALLOW_HOST_BASH=1), for a definition \
                     whose subject sets `host_bash`",
                    if workspace_write_sandbox_enforced() {
                        "does"
                    } else {
                        "does not"
                    }
                )));
            }
        }
    }
    Ok(unrestricted_bash(config))
}

/// Owner of `Eval.embeddedHostBashAdmitted` (`Proofs/Runtime/Eval.lean`).
pub(super) fn embedded_host_bash_admitted(
    subject_opts_in: bool,
    sandbox_enforced: bool,
    workspace_write_grant: bool,
) -> bool {
    subject_opts_in && sandbox_enforced && workspace_write_grant
}

pub(super) fn host_bash(config: &PackConfig) -> impl Iterator<Item = (&str, &BashTools)> {
    config.tools.iter().filter_map(|tools| {
        let bash = tools.host.as_ref().and_then(|host| host.bash.as_ref())?;
        (bash.mode != BashMode::Off).then_some((tools.tools_id.as_str(), bash))
    })
}

fn unrestricted_bash(config: &PackConfig) -> Option<String> {
    host_bash(config)
        .find(|(_, bash)| bash.mode == BashMode::Unrestricted)
        .map(|(tools_id, _)| tools_id.to_owned())
}

pub(super) fn materialize_pack(cell: &FrozenCell, pack: &LoadedPack) -> Result<()> {
    if cell.pack_dir.join("manifest.json").exists() {
        return Ok(());
    }
    let cell_dir = cell
        .pack_dir
        .parent()
        .with_context(|| format!("{} has no cell directory", cell.pack_dir.display()))?;
    let staging = cell_dir.join("pack.tmp");
    for stale in [&staging, &cell.pack_dir] {
        if stale.exists() {
            std::fs::remove_dir_all(stale)
                .with_context(|| format!("removing {}", stale.display()))?;
        }
    }
    std::fs::create_dir_all(&staging).with_context(|| format!("creating {}", staging.display()))?;
    write_pack_files(&staging, &pack.files)?;
    std::fs::rename(&staging, &cell.pack_dir).with_context(|| {
        format!(
            "renaming {} to {}",
            staging.display(),
            cell.pack_dir.display()
        )
    })
}

pub(crate) fn write_pack_files(dir: &Path, files: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    for (path, bytes) in files {
        let destination = dir.join(path);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::write(&destination, bytes)
            .with_context(|| format!("writing {}", destination.display()))?;
    }
    Ok(())
}
