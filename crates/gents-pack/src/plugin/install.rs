use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use super::authority::{describe_plugin_authority, GrantError};
use super::model_binding::ModelBinding;
use super::store::{self, InstalledPlugin};
use super::{Manifold, PluginRunner};
use crate::pack::{PackManifest, PackPlugin};

/// What a consenting install grants `plugin`, described; `None` when it asks
/// for nothing.
pub fn authority_asked(plugin: &PackPlugin) -> Result<Option<String>> {
    Ok(
        super::authority::resolved_authority_description(plugin, &BTreeMap::new())?
            .map(|(description, _)| description),
    )
}

/// Whether the plugin runtime admits `artifact` as `plugin`.
pub fn admit(artifact: &[u8], plugin: &PackPlugin) -> Result<()> {
    PluginRunner::compile(artifact, plugin).map(|_| ())
}

/// What a consenting install with the install `variables` grants `plugin`,
/// once the plugin runtime admits `artifact` with those variables resolved as
/// staging resolves them.
pub fn admit_with_variables(
    artifact: &[u8],
    plugin: &PackPlugin,
    variables: &BTreeMap<String, Option<String>>,
) -> Result<Manifold> {
    let resolved = super::authority::resolve_plugin_variables(plugin, &|name| {
        variables.get(name).cloned().flatten()
    })?;
    admit_resolved(artifact, plugin, &resolved)?;
    super::authority::resolved_manifold(plugin, &resolved)
}

fn admit_resolved(
    artifact: &[u8],
    plugin: &PackPlugin,
    install_variables: &BTreeMap<String, String>,
) -> Result<()> {
    PluginRunner::compile_within_with_variables(
        artifact,
        plugin,
        install_variables,
        &Manifold::sealed(),
    )
    .map(|_| ())
}

/// The pack a plugin is installed from, as the plugin's record names it.
pub struct OwningPack<'a> {
    pub namespace: &'a str,
    pub coordinate: &'a str,
    pub version: &'a str,
    pub digest: &'a str,
    pub gents_version: Option<crate::pack::core_packs::Release>,
}

/// A plugin as its pack ships it: its declaration, its artifact bytes, its
/// rendered instructions, and the data collections it declares.
pub struct ShippedPlugin<'a> {
    pub declaration: &'a PackPlugin,
    pub artifact: &'a [u8],
    pub instructions: Option<String>,
    pub data_unique_keys: BTreeMap<String, Vec<Vec<String>>>,
    pub data_collection_fields: BTreeMap<String, Vec<String>>,
    pub data_collection_schemas: BTreeMap<String, String>,
}

pub fn install_from_pack(
    home: &Path,
    pack: &OwningPack<'_>,
    plugin: ShippedPlugin<'_>,
    consent: bool,
) -> Result<InstalledPlugin> {
    let lock = store::try_lock_store(home)?;
    install_from_pack_locked(&lock, home, pack, plugin, &BTreeMap::new(), consent)
        .map_err(Into::into)
}

fn install_from_pack_locked(
    lock: &store::StoreGuard,
    home: &Path,
    pack: &OwningPack<'_>,
    plugin: ShippedPlugin<'_>,
    variables: &BTreeMap<String, Option<String>>,
    consent: bool,
) -> Result<InstalledPlugin, GrantError> {
    let OwningPack {
        namespace: pack_namespace,
        coordinate: pack_coordinate,
        version: pack_version,
        digest: pack_digest,
        gents_version,
    } = *pack;
    let ShippedPlugin {
        declaration: plugin,
        artifact: artifact_bytes,
        instructions,
        data_unique_keys,
        data_collection_fields,
        data_collection_schemas,
    } = plugin;
    // The pack lifecycle already holds this lock across its transaction window; flock does not re-enter.
    lock.for_home(home)?;
    store::check_plugin_ownership(home, pack_namespace, &plugin.name, pack_coordinate)?;
    let install_variables = super::authority::resolve_plugin_variables(plugin, &|name| {
        variables.get(name).cloned().flatten()
    })?;
    let granted = store::grant_on_install_with_variables(
        home,
        pack_namespace,
        plugin,
        &install_variables,
        consent,
    )?;
    let model_binding = match store::read_record(home, pack_namespace, &plugin.name) {
        Ok(previous) => Some(previous)
            .filter(|previous| previous.declaration.model_slot == plugin.model_slot)
            .and_then(|previous| previous.model_binding),
        Err(error) if store::is_not_found(&error) => None,
        Err(error) => {
            tracing::warn!(
                plugin = %plugin.name,
                error = %format!("{error:#}"),
                "the previous plugin record is unreadable; its model binding is not carried over"
            );
            None
        }
    };
    admit_resolved(artifact_bytes, plugin, &install_variables)
        .with_context(|| format!("admitting pack plugin {}", plugin.name))?;
    let effective = granted.clone().unwrap_or_else(Manifold::sealed);
    if let Some(description) = describe_plugin_authority(plugin, &effective) {
        tracing::info!(
            plugin = %plugin.name,
            namespace = pack_namespace,
            authority = %description,
            "installed pack plugin",
        );
    }
    let digest_hex = store::content_digest_hex(artifact_bytes);
    let unpacked_source = crate::pack::store::PackStore::unpacked_asset_path_in_home(
        home,
        pack_digest,
        &plugin.artifact,
    );
    store::store_bytes_from_path(
        home,
        &digest_hex,
        unpacked_source.as_deref(),
        artifact_bytes,
    )?;
    let record = InstalledPlugin {
        namespace: pack_namespace.to_owned(),
        name: plugin.name.clone(),
        version: pack_version.to_owned(),
        digest: format!("sha256:{digest_hex}"),
        language: plugin.language.clone(),
        declaration: plugin.clone(),
        granted,
        instructions,
        owner_pack_coordinate: Some(pack_coordinate.to_owned()),
        owner_pack_digest: Some(pack_digest.to_owned()),
        model_binding,
        data_unique_keys,
        data_collection_fields,
        data_collection_schemas,
        gents_version,
        install_variables,
    };
    store::write_record(home, &record)?;
    Ok(record)
}

pub fn install_pack_plugins<'a>(
    home: &Path,
    manifest: &PackManifest,
    pack_digest: &str,
    asset: impl Fn(&str) -> Result<&'a [u8]>,
    consent: bool,
) -> Result<Vec<InstalledPlugin>> {
    install_pack_plugins_and_publish(home, manifest, pack_digest, asset, consent, |_| Ok(()))
}

/// [`install_pack_plugins`], publishing the installed records locally under
/// the same store lock with `publish_local`, and restoring the previous
/// records when either step fails.
pub fn install_pack_plugins_and_publish<'a>(
    home: &Path,
    manifest: &PackManifest,
    pack_digest: &str,
    asset: impl Fn(&str) -> Result<&'a [u8]>,
    consent: bool,
    publish_local: impl FnOnce(&[InstalledPlugin]) -> Result<()>,
) -> Result<Vec<InstalledPlugin>> {
    let lock = store::try_lock_store(home)?;
    store::list_records(home)?;
    let previous = snapshot_pack_plugin_records(home, manifest)?;
    let result = (|| {
        let installed = install_pack_plugins_locked(
            &lock,
            home,
            manifest,
            pack_digest,
            &BTreeMap::new(),
            asset,
            consent,
        )?;
        publish_local(&installed)?;
        Ok(installed)
    })();
    if let Err(error) = result {
        rollback_pack_plugin_records(home, &previous).with_context(|| {
            format!("restoring plugin records after installation failed: {error:#}")
        })?;
        return Err(error);
    }
    result
}

fn install_pack_plugins_locked<'a>(
    lock: &store::StoreGuard,
    home: &Path,
    manifest: &PackManifest,
    pack_digest: &str,
    variables: &BTreeMap<String, Option<String>>,
    asset: impl Fn(&str) -> Result<&'a [u8]>,
    consent: bool,
) -> Result<Vec<InstalledPlugin>, GrantError> {
    lock.for_home(home)?;
    let pack_coordinate = format!("{}/{}", manifest.metadata.namespace, manifest.name);
    let gents_version =
        crate::pack::core_packs::declared_release(manifest).map_err(anyhow::Error::from)?;
    manifest
        .metadata
        .plugins
        .iter()
        .map(|plugin| {
            let instructions = plugin
                .instructions
                .as_deref()
                .map(|path| crate::pack::tool_instructions(&plugin.name, asset(path)?))
                .transpose()?;
            let (data_unique_keys, data_collection_fields, data_collection_schemas) =
                crate::pack::plugin_data_unique_keys(manifest, plugin, &asset)?;
            install_from_pack_locked(
                lock,
                home,
                &OwningPack {
                    namespace: &manifest.metadata.namespace,
                    coordinate: &pack_coordinate,
                    version: &manifest.version,
                    digest: pack_digest,
                    gents_version,
                },
                ShippedPlugin {
                    declaration: plugin,
                    artifact: asset(&plugin.artifact)?,
                    instructions,
                    data_unique_keys,
                    data_collection_fields,
                    data_collection_schemas,
                },
                variables,
                consent,
            )
        })
        .collect()
}

#[cfg(any(test, feature = "test-fixtures"))]
pub fn bind_plugin_slots(
    home: &Path,
    manifest: &PackManifest,
    owner: &str,
    bindings: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    let lock = store::try_lock_store(home)?;
    Ok(
        bind_plugin_slots_locked(&lock, home, manifest, owner, bindings)?
            .iter()
            .map(|record| format!("{}/{}", record.namespace, record.name))
            .collect(),
    )
}

fn bind_plugin_slots_locked(
    lock: &store::StoreGuard,
    home: &Path,
    manifest: &PackManifest,
    owner: &str,
    bindings: &BTreeMap<String, String>,
) -> Result<Vec<InstalledPlugin>> {
    lock.for_home(home)?;
    let mut bound = Vec::new();
    for plugin in &manifest.metadata.plugins {
        let Some(profile_id) = plugin
            .model_slot
            .as_ref()
            .and_then(|slot| bindings.get(slot))
        else {
            continue;
        };
        let coordinate = format!("{}/{}", manifest.metadata.namespace, plugin.name);
        bound.push(set_model_binding_locked(
            lock,
            home,
            &coordinate,
            Some(ModelBinding {
                node_did: owner.to_owned(),
                profile_id: profile_id.clone(),
            }),
        )?);
    }
    Ok(bound)
}

pub fn set_model_binding(
    home: &Path,
    coordinate: &str,
    binding: Option<ModelBinding>,
) -> Result<InstalledPlugin> {
    let lock = store::try_lock_store(home)?;
    set_model_binding_locked(&lock, home, coordinate, binding)
}

fn set_model_binding_locked(
    lock: &store::StoreGuard,
    home: &Path,
    coordinate: &str,
    binding: Option<ModelBinding>,
) -> Result<InstalledPlugin> {
    lock.for_home(home)?;
    let (namespace, name) = gents_documents::plugin_coordinate::parse_coordinate(coordinate)?;
    let mut record = store::read_record(home, namespace, name)
        .with_context(|| format!("plugin {coordinate} is not installed"))?;
    anyhow::ensure!(
        record.declaration.model_slot.is_some(),
        "plugin {coordinate} does not call a model, so it has no slot to bind"
    );
    record.model_binding = binding;
    store::write_record(home, &record)?;
    Ok(record)
}

fn snapshot_pack_plugin_records(
    home: &Path,
    manifest: &PackManifest,
) -> Result<Vec<(String, String, Option<InstalledPlugin>)>> {
    manifest
        .metadata
        .plugins
        .iter()
        .map(|plugin| {
            let previous =
                match store::read_record(home, &manifest.metadata.namespace, &plugin.name) {
                    Ok(record) => Some(record),
                    Err(error) if store::is_not_found(&error) => None,
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!(
                                "reading existing plugin {}/{} before installation",
                                manifest.metadata.namespace, plugin.name
                            )
                        })
                    }
                };
            Ok((
                manifest.metadata.namespace.clone(),
                plugin.name.clone(),
                previous,
            ))
        })
        .collect()
}

fn rollback_pack_plugin_records(
    home: &Path,
    previous: &[(String, String, Option<InstalledPlugin>)],
) -> Result<()> {
    for (namespace, name, record) in previous {
        match record {
            Some(record) => store::write_record(home, record),
            None => match store::read_record(home, namespace, name) {
                Ok(_) => store::remove_record(home, namespace, name).map(|_| ()),
                Err(error) if store::is_not_found(&error) => Ok(()),
                Err(error) => Err(error),
            },
        }
        .with_context(|| format!("restoring plugin {namespace}/{name}"))?;
    }
    Ok(())
}

struct StagedPluginRecords {
    home: std::path::PathBuf,
    _lock: store::StoreGuard,
    previous: Vec<(String, String, Option<InstalledPlugin>)>,
    dropped_digests: std::collections::BTreeSet<String>,
}

/// Holds the plugin store lock from staging through the node's configuration
/// commit, where installed pins are rechecked (`plugin_replacement_conflict_in_txn`),
/// so a concurrent publisher cannot change a pinned artifact between that check
/// and the configuration write.
pub(crate) struct StagedPluginInstall {
    records: Option<StagedPluginRecords>,
    cleanup: gents_store::drop_cleanup::DropCleanup,
    pub(crate) installed: Vec<InstalledPlugin>,
    pub(crate) dropped: Vec<InstalledPlugin>,
}

impl StagedPluginInstall {
    pub(crate) fn previous_plugins(&self) -> Vec<InstalledPlugin> {
        self.records
            .as_ref()
            .map(|records| {
                records
                    .previous
                    .iter()
                    .filter_map(|(_, _, record)| record.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) async fn finish(mut self, committed: bool) -> Result<()> {
        let records = self.records.take();
        nuclei::task::spawn_blocking(move || {
            if let Some(records) = records {
                if committed {
                    store::release_unreferenced_bytes_locked(
                        &records._lock,
                        &records.home,
                        &records.dropped_digests,
                    )?;
                } else {
                    rollback_pack_plugin_records(&records.home, &records.previous)?;
                }
            }
            Ok(())
        })
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?
    }
}

impl Drop for StagedPluginInstall {
    fn drop(&mut self) {
        if let Some(records) = self.records.take() {
            self.cleanup.spawn(async move {
                let _ = nuclei::task::spawn_blocking(move || {
                    if let Err(error) = rollback_pack_plugin_records(&records.home, &records.previous) {
                        tracing::error!(%error, "failed to restore plugin records after cancellation");
                    }
                })
                .await;
            });
        }
    }
}

pub(crate) fn stage_asset_paths(
    manifest: &PackManifest,
) -> Result<std::collections::BTreeSet<&str>> {
    let mut paths = crate::pack::sdl_paths(manifest);
    for plugin in &manifest.metadata.plugins {
        paths.insert(plugin.artifact.as_str());
        paths.extend(plugin.instructions.as_deref());
    }
    Ok(paths)
}

#[derive(Clone)]
pub(crate) struct PluginStageInput {
    pub(crate) manifest: PackManifest,
    pub(crate) digest: String,
    pub(crate) assets: BTreeMap<String, Vec<u8>>,
    pub(crate) bindings: BTreeMap<String, String>,
    pub(crate) variables: BTreeMap<String, Option<String>>,
}

pub(crate) async fn stage_pack_graph(
    writer: &store::StoreWriter,
    inputs: Vec<PluginStageInput>,
    consent: bool,
    owner: &str,
    cleanup: gents_store::drop_cleanup::DropCleanup,
) -> Result<StagedPluginInstall, GrantError> {
    stage_pack_graph_with_wait(writer, inputs, consent, owner, store::LEASE_WAIT, cleanup).await
}

pub(crate) async fn stage_pack_graph_with_wait(
    writer: &store::StoreWriter,
    inputs: Vec<PluginStageInput>,
    consent: bool,
    owner: &str,
    lease_wait: std::time::Duration,
    cleanup: gents_store::drop_cleanup::DropCleanup,
) -> Result<StagedPluginInstall, GrantError> {
    if owner.is_empty() && inputs.iter().any(|input| !input.bindings.is_empty()) {
        return Err(anyhow::anyhow!("plugin slot bindings require an owner").into());
    }
    let lock = writer
        .lock_until(nuclei::time::Instant::now() + lease_wait)
        .await?;
    let home = writer.home().to_owned();
    let owner = owner.to_owned();
    nuclei::task::spawn_blocking(move || {
        let existing_records = store::list_records(&home)?;
        let mut previous = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut dropped_candidates: Vec<(String, InstalledPlugin)> = Vec::new();
        for input in &inputs {
            for record in snapshot_pack_plugin_records(&home, &input.manifest)? {
                if !seen.insert((record.0.clone(), record.1.clone())) {
                    return Err(anyhow::anyhow!(
                        "pack graph names plugin {}/{} more than once",
                        record.0,
                        record.1
                    )
                    .into());
                }
                previous.push(record);
            }
        }
        for input in &inputs {
            let coordinate = format!(
                "{}/{}",
                input.manifest.metadata.namespace, input.manifest.name
            );
            let next_names: Vec<String> = input
                .manifest
                .metadata
                .plugins
                .iter()
                .map(|plugin| plugin.name.clone())
                .collect();
            let owned_existing: Vec<&InstalledPlugin> = existing_records
                .iter()
                .filter(|existing| {
                    existing.owner_pack_coordinate.as_deref() == Some(coordinate.as_str())
                })
                .collect();
            let previous_names: Vec<String> = owned_existing
                .iter()
                .map(|existing| existing.name.clone())
                .collect();
            let dropped_names: std::collections::BTreeSet<String> =
                crate::pack::dropped_plugin_names(&previous_names, &next_names)
                    .into_iter()
                    .collect();
            for existing in owned_existing {
                if dropped_names.contains(&existing.name)
                    && seen.insert((existing.namespace.clone(), existing.name.clone()))
                {
                    previous.push((
                        existing.namespace.clone(),
                        existing.name.clone(),
                        Some(existing.clone()),
                    ));
                    dropped_candidates.push((coordinate.clone(), existing.clone()));
                }
            }
        }
        let result = (|| {
            let mut installed = Vec::new();
            for input in inputs {
                let mut records = install_pack_plugins_locked(
                    &lock,
                    &home,
                    &input.manifest,
                    &input.digest,
                    &input.variables,
                    |path| {
                        input
                            .assets
                            .get(path)
                            .map(Vec::as_slice)
                            .with_context(|| format!("missing pack asset {path}"))
                    },
                    consent,
                )?;
                for bound in bind_plugin_slots_locked(
                    &lock,
                    &home,
                    &input.manifest,
                    &owner,
                    &input.bindings,
                )? {
                    if let Some(record) =
                        records.iter_mut().find(|record| record.name == bound.name)
                    {
                        *record = bound;
                    }
                }
                installed.extend(records);
            }
            let mut dropped = Vec::new();
            for (coordinate, obsolete) in &dropped_candidates {
                if store::remove_record_if_owned_locked(
                    &lock,
                    &home,
                    &obsolete.namespace,
                    &obsolete.name,
                    coordinate,
                    &obsolete.digest,
                )? {
                    dropped.push(obsolete.clone());
                }
            }
            Ok((installed, dropped))
        })();
        match result {
            Ok((installed, dropped)) => {
                let dropped_digests = dropped.iter().map(|plugin| plugin.digest.clone()).collect();
                Ok(StagedPluginInstall {
                    records: Some(StagedPluginRecords {
                        home,
                        _lock: lock,
                        previous,
                        dropped_digests,
                    }),
                    cleanup,
                    installed,
                    dropped,
                })
            }
            Err(error) => {
                rollback_pack_plugin_records(&home, &previous).with_context(|| {
                    format!("restoring plugin records after installation failed: {error:#}")
                })?;
                Err(error)
            }
        }
    })
    .join()
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?
}
