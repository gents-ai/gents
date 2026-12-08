use super::scope::resolve_plugin_slot_owner;
use super::{plugin_notification_scope, resolve_scope_owner};
use crate::cli::*;
use anyhow::{Context, Result};
use futures_util::StreamExt;
use gents_pack::operations::pack::{admit_digest, parse_inference_slots};
use gents_pack::pack::install_flow::{
    check_wire_target, has_plugin_references, install_documents_pack_resolved_inner, merge,
    DocumentsInstallNode, DocumentsInstallRequest, LocalPackAccess,
};
use gents_pack::pack::installation_roots;
use gents_pack::pack::plugin_wire::{wire_pack_batch, SentPack, WireBatchOptions};
use gents_pack::pack::resolved_pack::{resolve_pack_source, ResolvedPack};
use gents_pack::pack::{PackChangeError, PackKind, PackManifest};
use gents_protocol::operations::pack::{PackActor, PackOperation};
use serde_json::json;

/// The engine's request for `args`, with its home resolved.
pub(crate) fn install_request(args: &PackInstallArgs) -> DocumentsInstallRequest {
    DocumentsInstallRequest {
        home: gents_service::home_state::resolve_home_dir(args.scope.home.as_deref()),
        remote: args.scope.graphql.is_some(),
        inference_slots: args.inference_slots.clone(),
        dependency_variables: args.dependency_variables.clone(),
        bind_agents: args.bind_agents.clone(),
        move_pin_tools: args.move_pin_tools.clone(),
        preview: args.preview,
        force_rebind_concrete_did: args.force_rebind_concrete_did,
        edited: args.drift.edited(),
        grant_authority: args.grant_authority,
        wire: args.wire.clone(),
        environment: Default::default(),
    }
}

/// The documents pack install: the CLI's single site that writes a documents
/// pack and its dependencies. `explicit` is false only when the pack is
/// installed as another pack's dependency.
pub(crate) async fn install_documents_pack(
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
    pack: &ResolvedPack,
    args: &PackInstallArgs,
    explicit: bool,
) -> Result<serde_json::Value, PackChangeError> {
    let dependencies = resolve_dependencies(pack, args).await?;
    install_documents_pack_inner(
        &DocumentsInstallNode {
            access,
            owner,
            local: None,
        },
        pack,
        args,
        explicit,
        dependencies,
        false,
    )
    .await
}

/// The archives of the packs `pack` declares as dependencies.
async fn resolve_dependencies(
    pack: &ResolvedPack,
    args: &PackInstallArgs,
) -> Result<Vec<ResolvedPack>> {
    let home = gents_service::home_state::resolve_home_dir(args.scope.home.as_deref());
    futures_util::stream::iter(pack.manifest().metadata.dependencies.iter())
        .map(|coordinate| resolve_pack_source(coordinate, args.registry.as_deref(), &home))
        .buffered(4)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect()
}

async fn install_documents_pack_inner(
    node: &DocumentsInstallNode<'_>,
    pack: &ResolvedPack,
    args: &PackInstallArgs,
    explicit: bool,
    dependencies: Vec<ResolvedPack>,
    refuse_unapproved_root: bool,
) -> Result<serde_json::Value, PackChangeError> {
    let DocumentsInstallNode { access, owner, .. } = *node;
    let request = install_request(args);
    if let gents_store::config_client::ConfigAccess::Graphql(endpoint) = access {
        let mut needs_runtime_store = false;
        for source in std::iter::once(pack).chain(dependencies.iter()) {
            if !source.manifest().metadata.plugins.is_empty()
                || !source.manifest().schemas.is_empty()
                || source
                    .manifest()
                    .metadata
                    .assets
                    .iter()
                    .any(|path| path.starts_with("schemas/"))
            {
                needs_runtime_store = true;
                break;
            }
            let Some(path) = source.manifest().config.as_deref() else {
                continue;
            };
            let config: serde_json::Value =
                serde_json::from_slice(source.asset(path)?).map_err(anyhow::Error::from)?;
            if has_plugin_references(&config) {
                needs_runtime_store = true;
                break;
            }
        }
        if needs_runtime_store && args.preview {
            return gents_host::http::pack_install_client::preview_remote(
                endpoint,
                owner,
                pack,
                &dependencies,
                &request,
                explicit,
            )
            .await
            .map_err(Into::into);
        }
        if needs_runtime_store {
            let installing = gents_pack::pack::install_flow::DocumentsInstallRequest {
                wire: Vec::new(),
                ..request.clone()
            };
            let approvals = super::wire::record_approvals(
                &request.home,
                owner,
                std::iter::once(pack).chain(&dependencies),
                &request.dependency_variables,
                &request.bind_agents,
            )
            .await?;
            let mut output = gents_host::http::pack_install_client::install_remote(
                endpoint,
                owner,
                pack,
                &dependencies,
                &installing,
                explicit,
            )
            .await?;
            if !request.wire.is_empty() {
                output["wired"] = wire_pack_batch(
                    access,
                    owner,
                    &request.home,
                    SentPack {
                        archive: pack,
                        approval: approvals.first(),
                    },
                    &request.wire,
                    WireBatchOptions::default(),
                    gents_host::http::pack_wire_client::SIGNERS,
                )
                .await?
                .into();
            }
            return Ok(output);
        }
    }
    install_documents_pack_resolved_inner(
        node,
        pack,
        &request,
        explicit,
        dependencies,
        &gents_tools::surface::PackRoots,
        refuse_unapproved_root,
    )
    .await
}

/// A plugins pack's slots as the review binds them, from the node its model
/// slots would run on. Without that node (offline, or no slots declared) the
/// preview still lists `inference_slots`, and the install itself checks the
/// bindings.
async fn plugin_inference_needs(
    scope: &ScopeArgs,
    manifest: &PackManifest,
    requested: &gents_pack::pack::PackInferenceBindings,
) -> Option<serde_json::Value> {
    if manifest.metadata.inference_slots.is_empty() {
        return None;
    }
    let (access, owner) = match resolve_scope_owner(scope).await {
        Ok(resolved) => resolved,
        Err(error) => {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(error.as_ref()), "plugins pack preview could not read the node's inference profiles");
            return None;
        }
    };
    let inference =
        gents_pack::pack::install_review::pack_inference(&access, &owner, manifest, requested)
            .await;
    if let Some(node) = access.local_node() {
        if let Err(error) = node.shutdown().await {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
        }
    }
    inference.map(|inference| gents_pack::pack::install_review::inference_needs(&[inference]))
}

/// Offline command access owns its node and store claim. DefraDB background
/// tasks may retain the database after a handle drops, so shutdown must finish
/// before this command releases its access. HTTP access has no owned node here.
#[cfg(test)]
pub(super) async fn install_documents_command_with_local(
    access: gents_store::config_client::ConfigAccess,
    pack: &ResolvedPack,
    args: &PackInstallArgs,
    local_endpoint: Option<gents_store::config_client::GraphqlEndpoint>,
) -> Result<(), PackChangeError> {
    let (receipt, failed_step) =
        Box::pin(install_documents_report(access, pack, args, local_endpoint)).await?;
    crate::print_json(&receipt)?;
    match failed_step {
        Some(failed) => Err(anyhow::anyhow!(
            "the pack is installed, but {failed}; the receipt above lists each step that failed and the command that completes it"
        )
        .into()),
        None => Ok(()),
    }
}

/// The install's receipt, and the step that failed after the install
/// committed: the pack is on the node by then, so its receipt is returned
/// with the failed step named rather than lost with the error.
pub(super) async fn install_documents_report(
    access: gents_store::config_client::ConfigAccess,
    pack: &ResolvedPack,
    args: &PackInstallArgs,
    local_endpoint: Option<gents_store::config_client::GraphqlEndpoint>,
) -> Result<(serde_json::Value, Option<String>), PackChangeError> {
    let result = async {
        let mut failed_step = None;
        let (home, owner, local) = async {
            let home = gents_service::home_state::resolve_home_dir(args.scope.home.as_deref());
            let bind_mode = if args.scope.graphql.is_some() {
                Some(ManifestNodeDidBindingArg::Live)
            } else {
                Some(ManifestNodeDidBindingArg::Home)
            };
            let owner = super::super::config::binding::resolve_target_node_did(
                args.scope.node_did.as_deref(),
                if args.scope.node_did.is_some() {
                    None
                } else {
                    bind_mode
                },
                args.scope.home.as_deref(),
                args.scope.graphql.as_deref(),
                Some(&access),
            )
            .await?;
            let local = if let Some(endpoint) = local_endpoint {
                let config = gents_service::home_state::read_init_config(&home)?
                    .context("home is not initialized")?;
                let runtime =
                    gents_service::home_state::load_initialized_home_identity(&home, &config)?;
                anyhow::ensure!(
                    runtime.did() == owner,
                    "selected Node does not match the held runtime"
                );
                let node = access
                    .local_node()
                    .context("local pack install requires the owned Node")?
                    .clone();
                Some(LocalPackAccess {
                    writer: gents_store::config_client::ConfigAccess::Graphql(endpoint),
                    schema: gents_store::config_client::ConfigAccess::local_as(
                        node,
                        identity::Did::new(&owner)?,
                    ),
                    runtime,
                })
            } else {
                None
            };
            anyhow::Ok((home, owner, local))
        }
        .await?;
        // Refused before anything is resolved or written.
        let reviewed = args
            .root_agents
            .as_deref()
            .map(installation_roots::reviewed_root_agents)
            .transpose()?;
        let dependencies = resolve_dependencies(pack, args).await?;
        // The root pack and its dependencies: the packs whose records the
        // grant reads, whichever install first put them on the node.
        let coordinates: Vec<String> = std::iter::once(pack)
            .chain(&dependencies)
            .map(|source| {
                format!(
                    "{}/{}",
                    source.manifest().metadata.namespace,
                    source.manifest().name
                )
            })
            .collect();
        let mut output = install_documents_pack_inner(
            &DocumentsInstallNode {
                access: &access,
                owner: &owner,
                local: local.as_ref(),
            },
            pack,
            args,
            args.explicit,
            dependencies,
            true,
        )
        .await?;
        if !args.preview {
            // What the approver was shown: the rows a separate review named
            // back, or with none given the rows of this install's own plan,
            // which its receipt lists and `--grant-authority` approves.
            let planned = installation_roots::take_planned_root_agents(&mut output);
            let shown = reviewed.unwrap_or(planned);
            let readers = match gents_pack::pack::installer_tool_root(&access, &owner, None).await
            {
                Ok(supplied) => {
                    gents_tools::surface::grant_pack_root_readers(
                        &access,
                        &owner,
                        &coordinates,
                        &shown,
                        supplied.as_deref(),
                        args.grant_authority,
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            match readers {
                Ok(readers) => {
                    if readers.iter().any(|reader| reader.get("failed").is_some()) {
                        failed_step =
                            Some("an agent it ships was not granted its tool root".to_owned());
                    }
                    if !readers.is_empty() {
                        output["host_tool_roots"] = readers.into();
                    }
                }
                Err(error) => {
                    failed_step =
                        Some("the tool roots its agents need could not be read".to_owned());
                    output["host_tool_roots_failed"] = json!({
                        "error": format!("{error:#}"),
                        "next": "repeat the install with --grant-authority once the cause is resolved",
                    });
                }
            }
        }
        if !args.wire.is_empty() && args.scope.graphql.is_none() {
            output["wired"] = wire_pack_batch(
                &access,
                &owner,
                &home,
                SentPack {
                    archive: pack,
                    approval: None,
                },
                &args.wire,
                WireBatchOptions {
                    preview: args.preview,
                    ..WireBatchOptions::default()
                },
                gents_host::http::pack_wire_client::SIGNERS,
            )
            .await?
            .into();
        }
        Ok::<_, PackChangeError>((output, failed_step))
    }
    .await;
    if let Some(node) = access.local_node() {
        if let Err(error) = node.shutdown().await {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
        }
    }
    result
}

pub(crate) async fn install(args: PackInstallArgs) -> Result<(), PackChangeError> {
    let (receipt, failed_step) = Box::pin(install_report(args)).await?;
    crate::print_json(&receipt)?;
    match failed_step {
        Some(failed) => Err(anyhow::anyhow!(
            "the pack is installed, but {failed}; the receipt above lists each step that failed and the command that completes it"
        )
        .into()),
        None => Ok(()),
    }
}

pub(crate) async fn install_value(
    args: PackInstallArgs,
) -> Result<serde_json::Value, PackChangeError> {
    let (receipt, failed_step) = Box::pin(install_report(args)).await?;
    match failed_step {
        Some(failed) => Err(crate::request_helpers::pack_change_error_with_report(
            anyhow::anyhow!(
                "the pack is installed, but {failed}; the receipt above lists each step that failed and the command that completes it"
            )
            .into(),
            receipt,
        )),
        None => Ok(receipt),
    }
}

async fn install_report(
    args: PackInstallArgs,
) -> Result<(serde_json::Value, Option<String>), PackChangeError> {
    let home = gents_service::home_state::resolve_home_dir(args.scope.home.as_deref());
    let pack = resolve_pack_source(&args.package, args.registry.as_deref(), &home).await?;
    tracing::info!(package = %args.package, source = %pack.describe(), "resolved pack");
    admit_digest(
        PackActor::User,
        PackOperation::Install,
        !args.preview,
        args.expect_digest.as_deref(),
        pack.digest(),
    )
    .map_err(|error| PackChangeError::Refused {
        next: crate::next_call::command(
            error.recovery(PackOperation::Install),
            Some(&args.package),
        ),
        error,
    })?;
    check_wire_target(pack.manifest(), &args.wire)?;
    args.output.ensure_supported(
        "config pack install",
        &[crate::cli::output_format::OutputFormat::Json],
    )?;
    match pack.manifest().metadata.kind {
        PackKind::Documents => {
            let (access, _, local_endpoint) = crate::resolve_pack_config_access(
                args.scope.home.as_deref(),
                args.scope.graphql.as_deref(),
            )
            .await?;
            Box::pin(install_documents_report(
                access,
                &pack,
                &args,
                local_endpoint,
            ))
            .await
        }
        PackKind::Assets | PackKind::Plugins => {
            if !args.move_pin_tools.is_empty() && pack.manifest().metadata.plugins.is_empty() {
                return Err(anyhow::anyhow!(
                    "--move-pin-tools requires a replacement plugin in the selected pack"
                )
                .into());
            }
            if !args.dependency_variables.is_empty() {
                return Err(anyhow::anyhow!(
                    "--dependency-variable applies only to document packs with dependencies"
                )
                .into());
            }
            let requested = parse_inference_slots(&args.inference_slots).map_err(|error| {
                PackChangeError::Refused {
                    next: crate::next_call::command(
                        error.recovery(PackOperation::Install),
                        Some(&args.package),
                    ),
                    error,
                }
            })?;
            if args.scope.graphql.is_some()
                || (args.scope.node_did.is_some() && requested.is_empty())
                || args.force_rebind_concrete_did
            {
                return Err(anyhow::anyhow!(
                    "asset and plugins packs install locally with --home; identity flags do not apply"
                )
                .into());
            }
            if args.preview {
                let mut preview = json!({
                    "pack": pack.manifest().name,
                    "source": pack.label(),
                    "digest": pack.digest(),
                    "inference_slots": pack.manifest().metadata.inference_slots,
                    "kind": pack.manifest().metadata.kind,
                    "would_write": false,
                });
                merge(
                    &mut preview,
                    gents_pack::pack::install_review::identity_and_authority(pack.manifest(), &[])?,
                );
                if let Some(needs) =
                    plugin_inference_needs(&args.scope, pack.manifest(), &requested).await
                {
                    preview["inference_needs"] = needs;
                }
                if !args.wire.is_empty() {
                    let (access, owner) = resolve_scope_owner(&args.scope).await?;
                    let home =
                        gents_service::home_state::resolve_home_dir(args.scope.home.as_deref());
                    let wired = wire_pack_batch(
                        &access,
                        &owner,
                        &home,
                        SentPack {
                            archive: &pack,
                            approval: None,
                        },
                        &args.wire,
                        WireBatchOptions {
                            preview: true,
                            ..WireBatchOptions::default()
                        },
                        gents_host::http::pack_wire_client::SIGNERS,
                    )
                    .await;
                    if let Some(node) = access.local_node() {
                        if let Err(error) = node.shutdown().await {
                            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
                        }
                    }
                    preview["wired"] = wired?.into();
                }
                return Ok((preview, None));
            }
            let slot_owner =
                resolve_plugin_slot_owner(&args.scope, pack.manifest(), &requested).await?;
            let home = args
                .scope
                .home
                .clone()
                .context("asset and plugins packs require --home")?;
            let notification_scope = plugin_notification_scope(&home).await?;
            if let Some((gents_store::config_client::ConfigAccess::Graphql(endpoint), owner)) =
                &notification_scope
            {
                let dependencies =
                    futures_util::stream::iter(pack.manifest().metadata.dependencies.iter())
                        .map(|coordinate| {
                            resolve_pack_source(coordinate, args.registry.as_deref(), &home)
                        })
                        .buffered(4)
                        .collect::<Vec<_>>()
                        .await
                        .into_iter()
                        .collect::<Result<Vec<_>>>()?;
                let approvals = super::wire::record_approvals(
                    &home,
                    owner,
                    std::iter::once(&pack).chain(&dependencies),
                    &args.dependency_variables,
                    &args.bind_agents,
                )
                .await?;
                let mut result = gents_host::http::pack_install_client::install_remote(
                    endpoint,
                    owner,
                    &pack,
                    &dependencies,
                    &DocumentsInstallRequest {
                        wire: Vec::new(),
                        ..install_request(&args)
                    },
                    true,
                )
                .await?;
                if !args.wire.is_empty() && !args.preview {
                    result["wired"] = wire_pack_batch(
                        &gents_store::config_client::ConfigAccess::Graphql(endpoint.clone()),
                        owner,
                        &home,
                        SentPack {
                            archive: &pack,
                            approval: approvals.first(),
                        },
                        &args.wire,
                        WireBatchOptions::default(),
                        gents_host::http::pack_wire_client::SIGNERS,
                    )
                    .await?
                    .into();
                }
                return Ok((result, None));
            }
            if !args.move_pin_tools.is_empty() && notification_scope.is_none() {
                return Err(
                    anyhow::anyhow!("moving plugin pins requires an initialized home").into(),
                );
            }
            let move_pin_tools = args.move_pin_tools.clone();
            let notify_scope = notification_scope.clone();
            let notify_home = home.clone();
            let result = gents_pack::pack::plugin_lifecycle::install(
                &home,
                pack.archive(),
                args.grant_authority,
                gents_pack::pack::plugin_lifecycle::PluginSlotBindings {
                    owner: slot_owner.as_deref(),
                    bindings: &requested,
                },
                gents_pack::pack::InstalledVia::Operator,
                pack.provenance(),
                move |identity, changes| {
                    let home = notify_home;
                    async move {
                        if let Some((access, owner)) = notify_scope {
                            gents_pack::pack::record_staged_plugin_store_change(
                                &access,
                                &owner,
                                gents_pack::pack::PluginStoreLocation {
                                    home: &home,
                                    coordinate: &identity.coordinate,
                                },
                                Some(&identity),
                                &changes,
                                &move_pin_tools,
                                &gents_inference::resolved::ProviderProfilePolicy,
                            )
                            .await
                        } else {
                            let observation = match gents_pack::pack::observe_home_node(&home) {
                                gents_pack::pack::PluginRetirementObservation::NoNode => {
                                    gents_pack::pack::PluginRetirementObservation::NoNode
                                }
                                _ => gents_pack::pack::PluginRetirementObservation::Unobserved,
                            };
                            let (namespace, _) = gents_pack::pack::registry::split_pack_coordinate(
                                &identity.coordinate,
                            );
                            let next_plugins: Vec<String> = identity
                                .plugins
                                .iter()
                                .map(|plugin| format!("{namespace}/{}", plugin.name))
                                .collect();
                            let mut previous_plugins = next_plugins.clone();
                            previous_plugins.extend(changes.dropped_plugin_coordinates());
                            if gents_pack::pack::decide_plugin_update_retirement(
                                observation,
                                &[],
                                &[],
                                &previous_plugins,
                                &next_plugins,
                            ) != gents_pack::pack::PluginRetirementDecision::Allow
                            {
                                return Err(gents_pack::pack::PluginStoreChangeError::Rejected(
                                    gents_pack::pack::PackRemovalError::NodeUnobserved.into(),
                                ));
                            }
                            Ok(())
                        }
                    }
                },
            )
            .await;
            if let Some((access, _)) = &notification_scope {
                if let Some(node) = access.local_node() {
                    if let Err(error) = node.shutdown().await {
                        tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
                    }
                }
            }
            let (record, installed_plugins) = result?;
            let root = home.join(&record.assets);
            let mut output = json!({
                "pack": pack.manifest().name,
                "digest": pack.digest(),
                "installed_assets": root,
                "installed_plugins": installed_plugins,
                "record": record,
                "source": pack.label(),
            });
            if !args.wire.is_empty() {
                let (access, owner) = resolve_scope_owner(&args.scope).await?;
                output["wired"] = wire_pack_batch(
                    &access,
                    &owner,
                    &home,
                    SentPack {
                        archive: &pack,
                        approval: None,
                    },
                    &args.wire,
                    WireBatchOptions::default(),
                    gents_host::http::pack_wire_client::SIGNERS,
                )
                .await?
                .into();
            }
            Ok((output, None))
        }
    }
}
