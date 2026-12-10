//! The documents pack install: the single site that writes a documents pack
//! and its dependencies once both are resolved, and the checks and previews
//! it reports before writing.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde_json::json;

use gents_protocol::operations::pack::{EditedDocuments, PackActor, PackVariables, VariableSource};

use crate::operations::pack::{
    dependency_overrides, drift_policy, install_value, parse_inference_slots, parse_variables,
    variable_source, InstallEnvironment,
};
use crate::pack::install_review;
use crate::pack::installation_roots::{self, InstallerRoots};
use crate::pack::resolved_pack::ResolvedPack;
use crate::pack::{PackChangeError, PackManifest};

/// What a documents pack install was asked for, as its engine reads it.
#[derive(Clone, Debug)]
pub struct DocumentsInstallRequest {
    /// The home whose asset cache, plugin store and install records the
    /// install uses.
    pub home: PathBuf,
    /// The node is reached over GraphQL: it has no local home to read plugins
    /// from or to record the install in.
    pub remote: bool,
    /// `NAME=PROFILE_ID` bindings of declared inference slots.
    pub inference_slots: Vec<String>,
    /// Install variables: `NAME=VALUE` for every pack of the install,
    /// `NAMESPACE/PACK:NAME=VALUE` for one of them.
    pub dependency_variables: Vec<String>,
    /// `SLOT=AGENT_DID`: the agent slots this install binds to existing
    /// agents of the node instead of making new ones
    /// ([`parse_agent_bindings`]).
    pub bind_agents: Vec<String>,
    pub move_pin_tools: Vec<String>,
    /// Report what the install would write, writing nothing.
    pub preview: bool,
    pub force_rebind_concrete_did: bool,
    pub edited: EditedDocuments,
    /// Allow the files, network or environment the pack's plugins ask for.
    pub grant_authority: bool,
    /// Agents to wire the pack's plugins into after the install.
    pub wire: Vec<String>,
    /// The environment the install's variables fall back to.
    pub environment: InstallEnvironment,
}

/// The stores a local install writes through: `writer` for the documents,
/// `schema` for collections, as the held `runtime` Node.
pub struct LocalPackAccess {
    pub writer: gents_store::config_client::ConfigAccess,
    pub schema: gents_store::config_client::ConfigAccess,
    pub runtime: std::sync::Arc<dyn gents_store::identity::NodeIdentity>,
}

pub fn has_plugin_references(config: &serde_json::Value) -> bool {
    config
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tools| {
            tools.iter().any(|tool| {
                tool.pointer("/integrations/plugins")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|plugins| !plugins.is_empty())
            })
        })
}

fn named_variable(name: &str, source: Option<&str>) -> serde_json::Value {
    json!({"name": name, "source": source.unwrap_or("default"), "present": source.is_some()})
}

fn variable_is_runtime_owned(name: &str) -> bool {
    name == "GENTS_PACK_NODE_DID"
        || name.starts_with(crate::pack::agent_bindings::AGENT_DID_VARIABLE_PREFIX)
}

/// What a User's install of `pack` would resolve each install variable from.
pub fn install_variable_preview(
    pack: &ResolvedPack,
    owner: &str,
    supplied: &PackVariables,
    environment: &InstallEnvironment,
) -> Result<serde_json::Value> {
    install_variable_preview_with(pack, owner, "install_literal", &|name| {
        supplied_value(supplied, environment, None, name)
            .and_then(|(value, source)| (!value.is_empty()).then_some(source))
    })
}

/// The value a User's install of `coordinate` reads for `name`, and where
/// it came from.
fn supplied_value(
    variables: &PackVariables,
    environment: &InstallEnvironment,
    coordinate: Option<&str>,
    name: &str,
) -> Option<(String, &'static str)> {
    let scoped = coordinate
        .and_then(|coordinate| variables.scoped.get(coordinate))
        .and_then(|values| values.get(name));
    let shared = variables.shared.get(name);
    let environment = (!crate::pack::is_agent_binding_variable(name))
        .then(|| environment.value(name))
        .flatten();
    match variable_source(
        PackActor::User,
        scoped.is_some(),
        shared.is_some(),
        environment.is_some(),
    ) {
        VariableSource::Scoped => scoped.cloned().map(|value| (value, "provided")),
        VariableSource::Shared => shared.cloned().map(|value| (value, "provided")),
        VariableSource::Environment => environment.map(|value| (value, "environment")),
        VariableSource::Unset => None,
    }
}

fn install_variable_preview_with(
    pack: &ResolvedPack,
    owner: &str,
    kind: &str,
    lookup: &dyn Fn(&str) -> Option<&'static str>,
) -> Result<serde_json::Value> {
    let path = pack
        .manifest()
        .config
        .as_deref()
        .context("pack has no configuration")?;
    let authored: serde_json::Value = serde_json::from_slice(pack.asset(path)?)
        .context("parsing pack config for variable preview")?;
    let placeholder = |_: &str| Some("named".into());
    let mut uses = crate::pack::interpolate::inspect_install_variables(&authored, &placeholder)?;
    for plugin in &pack.manifest().metadata.plugins {
        uses.extend(crate::plugin::authority::inspect_plugin_variables(
            plugin,
            &placeholder,
        )?);
    }
    let uses = uses
        .into_iter()
        .map(|entry| {
            let variables = entry
                .variables
                .keys()
                .map(|name| {
                    let source = if variable_is_runtime_owned(name) {
                        Some("runtime")
                    } else {
                        lookup(name)
                    };
                    named_variable(name, source)
                })
                .collect::<Vec<_>>();
            let mut value = json!({"path": entry.path, "variables": variables});
            if let Some(document) = variable_document(&authored, &entry.path, owner) {
                value["document"] = document;
            }
            value
        })
        .collect::<Vec<_>>();
    let runtime_environment = pack
        .manifest()
        .metadata
        .plugins
        .iter()
        .map(|plugin| {
            let manifold = crate::plugin::authority::declared_manifold(plugin)?;
            Ok(json!({"plugin": plugin.name,
            "declared": crate::plugin::authority::declared_environment(&manifold)}))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(
        json!({ "pack": format!("{}/{}", pack.manifest().metadata.namespace, pack.manifest().name),
        "kind": kind, "uses": uses, "runtime_environment": runtime_environment }),
    )
}

fn prepared_variables(
    pack: &ResolvedPack,
    dependencies: &[ResolvedPack],
    prepared: &crate::pack::PreparedDocumentPackInstall,
    supplied: &PackVariables,
    environment: &InstallEnvironment,
    owner: &str,
) -> Result<Vec<serde_json::Value>> {
    let kind = if prepared.preserves_root_values() {
        "upgrade"
    } else {
        "install_literal"
    };
    let root = install_variable_preview_with(pack, owner, kind, &|name| {
        let value = prepared.resolved_variables().get(name)?.as_ref()?;
        if value.is_empty() {
            return None;
        }
        Some(
            supplied_value(supplied, environment, None, name)
                .map_or("installed", |(_, source)| source),
        )
    })?;
    let mut previews = vec![root];
    for (source, dependency) in dependencies.iter().zip(&prepared.dependencies) {
        let installed = dependency.was_installed();
        let kind = if !dependency.installs_plugins() {
            "existing_installation"
        } else if installed {
            "upgrade"
        } else {
            "install_literal"
        };
        previews.push(install_variable_preview_with(
            source,
            owner,
            kind,
            &|name| {
                let value = dependency.resolved_variables().get(name)?.as_ref()?;
                if value.is_empty() {
                    return None;
                }
                if installed {
                    let explicit = supplied
                        .scoped
                        .get(&dependency.coordinate)
                        .is_some_and(|values| values.contains_key(name));
                    Some(if explicit { "provided" } else { "installed" })
                } else {
                    Some(
                        supplied_value(supplied, environment, Some(&dependency.coordinate), name)
                            .map_or("environment", |(_, source)| source),
                    )
                }
            },
        )?);
    }
    Ok(previews)
}

fn variable_document(
    authored: &serde_json::Value,
    path: &str,
    owner: &str,
) -> Option<serde_json::Value> {
    let mut segments = path.trim_start_matches('/').split('/');
    let dir = segments.next()?;
    if dir == "node" {
        return Some(json!({"collection": "Node", "id": owner}));
    }
    let collection = gents_store::collection::Collection::ALL
        .iter()
        .copied()
        .find(|collection| collection.dir_name() == Some(dir))?;
    let index = segments.next()?.parse::<usize>().ok()?;
    let id = authored
        .get(dir)?
        .get(index)?
        .get(collection.unique_field())?
        .as_str()?;
    let id = if crate::pack::interpolate::substitutes(id) {
        None
    } else {
        crate::pack::interpolate::interpolate_with(id, &|_| None).ok()
    };
    Some(json!({"collection": collection.graphql_type(), "id": id}))
}

/// Adds the privileged `Tools` an install ships to its preview. `variables`
/// holds each pack's install-variable preview; a `tools_id` a variable set is
/// shown as the review shows that document's id, never by its value.
fn review_privileged_tools(
    preview: &mut serde_json::Value,
    privileged: &[crate::operations::pack::PrivilegedToolsRequest],
    unadmitted: &[crate::operations::pack::PrivilegedToolsRequest],
    variables: &[serde_json::Value],
) {
    let shown_id = |entry: &crate::operations::pack::PrivilegedToolsRequest| {
        let declaring = variables
            .iter()
            .find(|uses| uses["pack"] == entry.coordinate.as_str())
            .map_or(&[][..], std::slice::from_ref);
        install_review::VariableFields::of(declaring)
            .shown_id(gents_store::collection::Collection::Tools, &entry.tools_id)
            .to_owned()
    };
    if !unadmitted.is_empty() {
        if !preview["authority"].is_array() {
            preview["authority"] = json!([]);
        }
        if let Some(authority) = preview["authority"].as_array_mut() {
            for entry in unadmitted {
                authority.push(json!({
                    "plugin": shown_id(entry),
                    "asks": format!("privileged Tools fields: {}", entry.fields.join(", ")),
                }));
            }
        }
    }
    preview["privileged_tools"] = json!({
        "tools": privileged
            .iter()
            .map(|entry| json!({
                "coordinate": entry.coordinate,
                "tools_id": shown_id(entry),
                "fields": entry.fields,
            }))
            .collect::<Vec<_>>(),
        "granted_with": "--grant-authority",
    });
}

/// Refuses a first-time install whose `root_review` would grant agents reader
/// on a published `WorkspaceRoot` without operator `--grant-authority` consent.
pub async fn refuse_unapproved_root_readers(
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
    coordinate: &str,
    root_review: Option<&serde_json::Value>,
) -> Result<(), PackChangeError> {
    let Some(published) = root_review.and_then(|review| review["reader_on"].as_str()) else {
        return Ok(());
    };
    // A reader grant has no recorded consent a reinstall could keep, so
    // only a first install is refused; a reinstall lists the step.
    let first = crate::pack::installed_pack_documents(access, owner, coordinate)
        .await?
        .is_empty();
    if !first {
        return Ok(());
    }
    let names = |field: &str| {
        root_review
            .and_then(|review| review[field].as_array())
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let root = root_review
        .and_then(|review| review["root"].as_str())
        .unwrap_or_default();
    Err(anyhow::anyhow!(
        "{coordinate} installs Tools ({}) whose agents ({}) run host tools under this node's tool root {root}, and installing it grants them reader on the published WorkspaceRoot {published}. Nothing was installed. Install it with --grant-authority to allow that",
        names("tools"),
        names("agents")
    )
    .into())
}

/// Installs `pack` with its already resolved `dependencies` through `access`.
/// `explicit` is false only when the pack is installed as another pack's
/// dependency. `roots` reads the installer's root the pack's agents take;
/// the result carries the rows of that plan for the grant that follows
/// ([`installation_roots::take_planned_root_agents`]).
pub async fn install_documents_pack_resolved(
    access: &gents_store::config_client::ConfigAccess,
    owner: &str,
    pack: &ResolvedPack,
    args: &DocumentsInstallRequest,
    explicit: bool,
    dependencies: Vec<ResolvedPack>,
    roots: &dyn InstallerRoots,
) -> Result<serde_json::Value, PackChangeError> {
    install_documents_pack_resolved_inner(
        &DocumentsInstallNode {
            access,
            owner,
            local: None,
        },
        pack,
        args,
        explicit,
        dependencies,
        roots,
        false,
    )
    .await
}

/// The node a documents-pack install writes to: `owner`, reached through
/// `access`, and through `local`'s stores when the install holds the node's
/// own Node.
#[derive(Clone, Copy)]
pub struct DocumentsInstallNode<'a> {
    pub access: &'a gents_store::config_client::ConfigAccess,
    pub owner: &'a str,
    pub local: Option<&'a LocalPackAccess>,
}

/// [`install_documents_pack_resolved`], writing through `node.local`'s
/// stores when the install holds the node's own Node. With
/// `refuse_unapproved_root`, a first install whose agents would be granted
/// reader on the installer's published root is refused, writing nothing,
/// unless it was given `grant_authority`.
pub async fn install_documents_pack_resolved_inner(
    node: &DocumentsInstallNode<'_>,
    pack: &ResolvedPack,
    args: &DocumentsInstallRequest,
    explicit: bool,
    dependencies: Vec<ResolvedPack>,
    roots: &dyn InstallerRoots,
    refuse_unapproved_root: bool,
) -> Result<serde_json::Value, PackChangeError> {
    let DocumentsInstallNode {
        access,
        owner,
        local,
    } = *node;
    let home = args.home.clone();
    let requested = parse_inference_slots(&args.inference_slots)?;
    let supplied = supplied_variables(&args.dependency_variables, &args.bind_agents)?;
    let environment =
        |name: &str| install_value(PackActor::User, &supplied, &args.environment, name);
    let origin_tag = crate::pack::pack_origin_tag(&format!(
        "{}/{}",
        pack.manifest().metadata.namespace,
        pack.manifest().name
    ))?;
    let shared_collections = if args.preview {
        install_review::shared_collections(access, pack.manifest(), |path| {
            Ok(pack.asset(path)?.to_vec())
        })
        .await
    } else {
        None
    };
    let review = |documents: Vec<serde_json::Value>,
                  needs: serde_json::Value,
                  root_variables: &std::collections::BTreeMap<String, Option<String>>,
                  dependency_variables: &[(
        &PackManifest,
        &std::collections::BTreeMap<String, Option<String>>,
    )]| {
        let mut preview = json!({
            "pack": pack.manifest().name,
            "source": pack.label(),
            "digest": pack.digest(),
            "owner": owner,
            "origin_tag": origin_tag,
            "dependencies": pack.manifest().metadata.dependencies,
            "declared_access": install_review::declared_access(&documents),
            "documents": documents,
            "collections": install_review::collections(pack.manifest(), |path| {
                Ok(pack.asset(path)?.to_vec())
            })?,
            "shared_collections": shared_collections,
            "inference_needs": needs,
            "would_write": false,
        });
        if !args.bind_agents.is_empty() {
            preview["bind_agents"] = agent_binding_preview(&args.bind_agents).into();
        }
        merge(
            &mut preview,
            install_review::identity_and_authority_with_variables(
                pack.manifest(),
                root_variables,
                dependency_variables,
            )?,
        );
        Ok::<_, anyhow::Error>(preview)
    };
    let overrides = dependency_overrides(&supplied);
    let dependency_archives = dependencies
        .iter()
        .map(ResolvedPack::archive)
        .collect::<Vec<_>>();
    let graph = crate::pack::PackGraphInputs {
        dependencies: &dependency_archives,
        requested: &requested,
        environment: &environment,
        overrides: &overrides,
    };
    let prepared = if let Some(local) = local {
        crate::pack::prepare_document_pack_archive_with_runtime(
            &crate::pack::InstallTarget {
                access,
                owner,
                plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(home.clone())),
                runtime: Some(local.runtime.as_ref()),
            },
            pack.archive(),
            &graph,
            local.runtime.as_ref(),
        )
        .await
    } else {
        crate::pack::prepare_document_pack_archive(
            &crate::pack::InstallTarget {
                access,
                owner,
                plugin_home: (!args.remote)
                    .then_some(&crate::plugin::store::StoreWriter::Offline(home.clone())),
                runtime: local.map(|local| local.runtime.as_ref()),
            },
            pack.archive(),
            &graph,
            crate::pack::InstalledVia::Operator,
        )
        .await
    };
    let mut prepared = match prepared {
        Ok(prepared) => prepared,
        // A preview reports the slots still to bind, so they can be chosen
        // and previewed again; the install itself still refuses them.
        Err(refusal) if args.preview => {
            let mut packs = Vec::new();
            for source in std::iter::once(pack).chain(&dependencies) {
                match install_review::pack_inference(access, owner, source.manifest(), &requested)
                    .await
                {
                    Some(inference) => packs.push(inference),
                    None => return Err(refusal),
                }
            }
            if packs.iter().all(install_review::PackInference::is_bound) {
                return Err(refusal);
            }
            let authored = crate::pack::load_pack_authoring_config(
                pack.manifest(),
                &crate::pack::PackInstallOptions {
                    node_did: owner.to_owned(),
                },
                &|path| Ok(pack.asset(path)?.to_vec()),
                &environment,
            )?;
            let variables = vec![install_variable_preview(
                pack,
                owner,
                &supplied,
                &args.environment,
            )?];
            let (root_vars, dep_vars) = unbound_preview_plugin_variables(
                pack,
                &dependencies,
                &supplied,
                &args.environment,
                &environment,
            );
            let dep_var_refs: Vec<_> = dep_vars
                .iter()
                .map(|(manifest, vars)| (*manifest, vars))
                .collect();
            let mut preview = review(
                install_review::authored_documents(
                    &authored,
                    &install_review::VariableFields::of(&variables),
                )?,
                install_review::inference_needs(&packs),
                &root_vars,
                &dep_var_refs,
            )?;
            preview["install_variables"] = json!(variables);
            return Ok(preview);
        }
        Err(refusal) => return Err(refusal),
    };
    ResolvedPack::record_graph_sources(&mut prepared, pack, &dependencies);
    prepared
        .prepare_pin_migration(
            local.map_or(access, |local| &local.writer),
            owner,
            pack.archive(),
            &args.move_pin_tools,
        )
        .await?;
    if !args.preview {
        let coordinate = format!(
            "{}/{}",
            pack.manifest().metadata.namespace,
            pack.manifest().name
        );
        crate::pack::command_authority::require_command_task_grant(
            access,
            owner,
            &coordinate,
            &prepared,
            args.grant_authority,
        )
        .await?;
        crate::operations::pack::require_privileged_tools_grant(
            &coordinate,
            pack.archive().digest(),
            &prepared,
            args.grant_authority,
        )?;
    }
    let inference = prepared.inference.clone();
    let dependency_inference = prepared.dependency_inference.clone();
    // The agents this install runs under its installer's root, from its own
    // plan: what the preview shows, what a first install asks approval for,
    // and what the receipt lists for the grant that follows.
    let planned = roots
        .planned_root_agents(access, owner, pack.manifest(), &prepared)
        .await?;
    let root_review = roots.root_review(access, owner, None, &planned).await?;
    let coordinate = format!(
        "{}/{}",
        pack.manifest().metadata.namespace,
        pack.manifest().name
    );
    if refuse_unapproved_root && !args.preview && !args.grant_authority {
        refuse_unapproved_root_readers(access, owner, &coordinate, root_review.as_ref()).await?;
    }
    if args.preview {
        let variables = prepared_variables(
            pack,
            &dependencies,
            &prepared,
            &supplied,
            &args.environment,
            owner,
        )?;
        let packs: Vec<_> = std::iter::once((pack.manifest(), inference.clone()))
            .chain(dependencies.iter().filter_map(|dependency| {
                let manifest = dependency.manifest();
                Some((manifest, dependency_inference.get(&manifest.name)?.clone()))
            }))
            .map(|(manifest, preview)| install_review::PackInference::bound(manifest, preview))
            .collect();
        let dep_var_refs: Vec<_> = prepared
            .dependencies
            .iter()
            .map(|dependency| (&dependency.manifest, dependency.resolved_variables()))
            .collect();
        let mut preview = review(
            install_review::documents_by_slot(
                &prepared.config,
                &prepared.agent_bindings,
                &install_review::VariableFields::of(&variables[..1]),
            )?,
            install_review::inference_needs(&packs),
            prepared.resolved_variables(),
            &dep_var_refs,
        )?;
        preview["inference"] = json!(inference);
        preview["dependency_inference"] = json!(dependency_inference);
        preview["install_variables"] = json!(variables);
        if let Some(mut review) = root_review {
            if review.get("reader_on").is_some() {
                review["granted_with"] = "--grant-authority".into();
            }
            preview["host_tool_roots"] = review;
        }
        let command_tasks =
            crate::pack::command_authority::command_tasks_needing_grant(access, owner, &prepared)
                .await?;
        if !command_tasks.is_empty() {
            preview["command_tasks"] = json!({
                "tasks": command_tasks,
                "granted_with": "--grant-authority",
            });
        }
        let privileged_tools = crate::operations::pack::privileged_tools_in_prepared(
            &coordinate,
            pack.archive().digest(),
            &prepared,
        );
        if !privileged_tools.is_empty() {
            let unadmitted = crate::operations::pack::unadmitted_privileged_tools(
                &coordinate,
                pack.archive().digest(),
                &prepared,
                false,
            );
            review_privileged_tools(&mut preview, &privileged_tools, &unadmitted, &variables);
        }
        return Ok(preview);
    }
    // A dependency installed on its own behalf (`explicit` false) writes no
    // home record, and a remote node has no local home to record in.
    let record_home = explicit && !args.remote;
    // Every pack that ships an asset class is materialized before any
    // write; the leases are held until the home record is written.
    let mut cache_leases = Vec::new();
    let mut materialized_assets = String::new();
    let mut dependency_assets = Vec::new();
    if record_home {
        for dependency in &dependencies {
            if let Some((assets, lease)) =
                crate::pack::home_install::materialize_asset_pack(&home, dependency.archive())?
            {
                dependency_assets.push((
                    format!(
                        "{}/{}",
                        dependency.manifest().metadata.namespace,
                        dependency.manifest().name
                    ),
                    assets,
                ));
                cache_leases.push(lease);
            }
        }
        if let Some((assets, lease)) =
            crate::pack::home_install::materialize_asset_pack(&home, pack.archive())?
        {
            materialized_assets = assets;
            cache_leases.push(lease);
        }
    }
    let dependency_coordinates: Vec<String> = dependencies
        .iter()
        .map(|dependency| {
            format!(
                "{}/{}",
                dependency.manifest().metadata.namespace,
                dependency.manifest().name
            )
        })
        .collect();
    let schema_access = local.map_or(access, |local| &local.schema);
    let writer = local.map_or(access, |local| &local.writer);
    let root_coordinate = format!(
        "{}/{}",
        pack.manifest().metadata.namespace,
        pack.manifest().name
    );
    // Decided before any collection is published or document committed, so a
    // home that cannot derive the pack's identity is refused with nothing
    // written.
    let pack_identity = if record_home {
        crate::pack::install_identity::decide_install_identity(
            &home,
            local.map(|local| local.runtime.as_ref()),
            &root_coordinate,
            crate::pack::install_identity::PackResources::of(pack.archive()),
        )
        .map_err(anyhow::Error::new)?
    } else {
        crate::pack::install_identity::InstallationIdentity::NotApplicable
    };
    let applied_schemas = crate::pack::apply_pack_graph_schemas_for_prepared(
        schema_access,
        owner,
        pack.archive(),
        &prepared,
    )
    .await
    .context("pack install schemas")?;
    let created_collections = applied_schemas.plan.owned_collections_for(&root_coordinate);
    let schemas = applied_schemas.phase.clone();
    let (apply, plugins) = match crate::pack::install_prepared_document_graph_with_finality(
        &crate::pack::InstallTarget {
            access: writer,
            owner,
            plugin_home: (!args.remote)
                .then_some(&crate::plugin::store::StoreWriter::Offline(home.clone())),
            runtime: local.map(|local| local.runtime.as_ref()),
        },
        pack.archive(),
        &prepared,
        crate::pack::DocumentGraphPolicy {
            drift: drift_policy(args.edited),
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
        args.grant_authority,
        explicit,
    )
    .await
    {
        Ok(done) => done,
        Err((error, rejected)) => {
            if rejected {
                if let Err(rollback_err) = applied_schemas.rollback(schema_access).await {
                    tracing::warn!(
                        error = %gents_protocol::error_chain::ErrorChain(rollback_err.as_ref()),
                        collections = ?applied_schemas.published_collections,
                        "failed to roll back newly published pack collections after rejected document transaction"
                    );
                }
            }
            return Err(*error);
        }
    };
    let mut identity = crate::pack::PackIdentity::new(
        pack.manifest(),
        pack.digest(),
        plugins
            .iter()
            .filter(|plugin| {
                plugin.owner_pack_coordinate.as_deref() == Some(root_coordinate.as_str())
            })
            .map(|plugin| crate::pack::InstalledPackPlugin {
                name: plugin.name.clone(),
                digest: plugin.digest.clone(),
            })
            .collect(),
    );
    identity.dependencies = dependency_coordinates;
    identity.explicit = explicit;
    if record_home {
        crate::pack::record_after_install(
            &home,
            crate::pack::HomePackInstall {
                coordinate: identity.coordinate.clone(),
                version: identity.version.clone(),
                digest: identity.digest.clone(),
                has_documents: true,
                assets: materialized_assets,
                dependency_assets,
                plugins: identity.plugins.clone(),
                installed_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                installed_via: Some(crate::pack::InstalledVia::Operator),
                source: Some(pack.provenance()),
                source_history: Vec::new(),
                created_collections,
                pack_identity,
            },
            crate::pack::InstalledVia::Operator,
            explicit,
        )
        .context("the pack documents were written, but the home install record was not")?;
    }
    let mut result = json!({
        "pack": pack.manifest().name,
        "source": pack.label(),
        "digest": pack.digest(),
        "owner": owner,
        "inference": inference,
        "dependency_inference": dependency_inference,
        "origin_tag": origin_tag,
        "dependencies": pack.manifest().metadata.dependencies,
        "schemas": schemas,
        "apply": apply,
    });
    installation_roots::attach_planned_root_agents(&mut result, &planned);
    Ok(result)
}

type PackVariableMap = std::collections::BTreeMap<String, Option<String>>;

fn unbound_preview_plugin_variables<'a>(
    pack: &ResolvedPack,
    dependencies: &'a [ResolvedPack],
    supplied: &PackVariables,
    install_environment: &InstallEnvironment,
    environment: &dyn Fn(&str) -> Option<String>,
) -> (PackVariableMap, Vec<(&'a PackManifest, PackVariableMap)>) {
    let root_vars = pack
        .manifest()
        .metadata
        .plugins
        .iter()
        .flat_map(crate::plugin::authority::plugin_variable_names)
        .map(|name| {
            let value = environment(&name);
            (name, value)
        })
        .collect();
    let dep_vars = dependencies
        .iter()
        .map(|dep| {
            let coordinate = format!(
                "{}/{}",
                dep.manifest().metadata.namespace,
                dep.manifest().name
            );
            let vars = dep
                .manifest()
                .metadata
                .plugins
                .iter()
                .flat_map(crate::plugin::authority::plugin_variable_names)
                .map(|name| {
                    let value =
                        supplied_value(supplied, install_environment, Some(&coordinate), &name)
                            .map(|(value, _)| value);
                    (name, value)
                })
                .collect();
            (dep.manifest(), vars)
        })
        .collect();
    (root_vars, dep_vars)
}

/// The variables one install was given: `NAME=VALUE` and
/// `NAMESPACE/PACK:NAME=VALUE` ([`parse_variables`]), and the agent slots it
/// binds ([`parse_agent_bindings`]) as shared variables of that install.
pub fn supplied_variables(variables: &[String], bind_agents: &[String]) -> Result<PackVariables> {
    let mut supplied = parse_variables(variables)?;
    for (name, agent) in parse_agent_bindings(bind_agents)? {
        anyhow::ensure!(
            supplied.shared.insert(name.clone(), agent).is_none(),
            "{name} is given both as a variable and by --bind-agent"
        );
    }
    Ok(supplied)
}

/// The installer's environment value of every install variable these packs'
/// configurations read that `supplied` does not already give. A hosted
/// install sends them with its request and the runtime plans from them
/// instead of its own environment (Lean `Pack.Operations.planEnvironment`).
/// Agent bindings and the runtime's node variable are never read from an
/// environment and stay out.
pub fn installer_environment(
    packs: &[&ResolvedPack],
    supplied: &PackVariables,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<std::collections::BTreeMap<String, String>> {
    let mut names = std::collections::BTreeSet::new();
    for pack in packs {
        for plugin in &pack.manifest().metadata.plugins {
            names.extend(crate::plugin::authority::plugin_variable_names(plugin));
        }
        let Some(path) = pack.manifest().config.as_deref() else {
            continue;
        };
        let config: serde_json::Value = serde_json::from_slice(pack.asset(path)?)
            .context("parsing pack config for install variables")?;
        // Interpolation reads an empty value as unset, which would end the
        // scan at the first name without a default.
        let uses = crate::pack::interpolate::inspect_install_variables(&config, &|_| {
            Some("named".into())
        })?;
        names.extend(
            uses.into_iter()
                .flat_map(|entry| entry.variables.into_keys()),
        );
    }
    Ok(names
        .into_iter()
        .filter(|name| {
            name != "GENTS_PACK_NODE_DID"
                && !crate::pack::is_agent_binding_variable(name)
                && !supplied.shared.contains_key(name)
        })
        .filter_map(|name| environment(&name).map(|value| (name, value)))
        .collect())
}

/// `--bind-agent SLOT=AGENT_DID` as the install variables that bind those
/// slots: the only source an agent binding is read from, never the
/// environment ([`crate::operations::pack::install_value`]).
pub fn parse_agent_bindings(
    values: &[String],
) -> Result<std::collections::BTreeMap<String, String>> {
    let mut provided = std::collections::BTreeMap::new();
    for item in values {
        let (slot, agent) = item
            .split_once('=')
            .filter(|(slot, agent)| !slot.trim().is_empty() && !agent.trim().is_empty())
            .with_context(|| format!("--bind-agent {item:?} must be SLOT=AGENT_DID"))?;
        anyhow::ensure!(
            provided
                .insert(
                    crate::pack::agent_binding_variable(slot.trim()),
                    agent.trim().to_owned()
                )
                .is_none(),
            "--bind-agent names slot {slot:?} more than once"
        );
    }
    Ok(provided)
}

/// What a preview lists for `--bind-agent`: each slot the installer binds
/// and the agent it takes.
fn agent_binding_preview(values: &[String]) -> Vec<serde_json::Value> {
    values
        .iter()
        .filter_map(|item| item.split_once('='))
        .map(|(slot, agent)| json!({"slot": slot.trim(), "agent_did": agent.trim(), "source": "provided"}))
        .collect()
}

/// Adds `from`'s fields to the object `into`.
pub fn merge(into: &mut serde_json::Value, from: serde_json::Value) {
    if let (Some(into), serde_json::Value::Object(from)) = (into.as_object_mut(), from) {
        into.extend(from);
    }
}

/// `--wire` acts on plugins this install places, so a pack that cannot ship
/// one refuses it before any write.
pub fn check_wire_target(manifest: &PackManifest, wire: &[String]) -> Result<()> {
    if wire.is_empty() {
        return Ok(());
    }
    anyhow::ensure!(
        !manifest.metadata.plugins.is_empty(),
        "--wire needs a pack that ships a plugin; {} ships none",
        manifest.name
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_plugin_routing_does_not_resolve_install_variables() {
        let config =
            json!({"tools": [{"integrations": {"plugins": [{"plugin": "${UNSET_PLUGIN}"}]}}]});
        assert!(has_plugin_references(&config));
        assert!(!has_plugin_references(
            &json!({"tools": [{"integrations": {"plugins": []}}]})
        ));
    }

    #[test]
    fn a_privileged_tools_preview_never_shows_a_variable_set_tools_id() {
        let (_guard, dir) = crate::test_support::fixture_pack_copy("dependee_fixture", &json!({}));
        let path = dir.join("pack_config.json");
        let mut config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        config["tools"][0]["tools_id"] = json!("${API_TOKEN}");
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        let (bytes, _) = crate::pack::archive::pack_dir(&dir).unwrap();
        let pack = ResolvedPack::received(
            crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap(),
            crate::pack::PackSource::Installed,
        )
        .unwrap();
        let supplied = supplied_variables(&["API_TOKEN=sk-live-secret".to_owned()], &[]).unwrap();
        let variables = [install_variable_preview(
            &pack,
            "did:key:zOwner",
            &supplied,
            &InstallEnvironment::default(),
        )
        .unwrap()];
        let request = crate::operations::pack::PrivilegedToolsRequest {
            coordinate: format!(
                "{}/{}",
                pack.manifest().metadata.namespace,
                pack.manifest().name
            ),
            digest: pack.digest().to_owned(),
            tools_id: "sk-live-secret".into(),
            fields: vec!["built_ins.enable_schema_tool".into()],
        };
        let mut preview = json!({});
        review_privileged_tools(
            &mut preview,
            std::slice::from_ref(&request),
            std::slice::from_ref(&request),
            &variables,
        );
        assert_eq!(preview["authority"][0]["plugin"], "[redacted]");
        assert_eq!(
            preview["privileged_tools"]["tools"][0]["tools_id"],
            "[redacted]"
        );
        assert!(!preview.to_string().contains("sk-live-secret"), "{preview}");
    }

    /// A hosted install sends the installer's value of every name its
    /// configurations read, also past a string whose name has no default, and
    /// leaves out what the install supplies or the runtime decides itself.
    #[test]
    fn a_hosted_install_sends_every_name_its_configurations_read() {
        let (_guard, dir) = crate::test_support::fixture_pack_copy("dependee_fixture", &json!({}));
        let path = dir.join("pack_config.json");
        let mut config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        config["agents"][0]["description"] = json!(
            "${GENTS_PACK_NODE_DID} ${OPENAI_MODEL} ${SUPPLIED} ${GENTS_PACK_BIND_AGENT_FIXTURE_DEPENDEE:-}"
        );
        config["contexts"][0]["display_name"] = json!("${FACTORY_DEV:-unset} ${LATER}");
        config["tools"][0]["display_name"] = json!("${API_TOKEN}");
        std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        let (bytes, _) = crate::pack::archive::pack_dir(&dir).unwrap();
        let pack = ResolvedPack::received(
            crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap(),
            crate::pack::PackSource::Installed,
        )
        .unwrap();
        let supplied = supplied_variables(
            &["SUPPLIED=given".to_owned()],
            &["fixture-dependee=did:key:agent".to_owned()],
        )
        .unwrap();
        let sent =
            installer_environment(&[&pack], &supplied, &|name| Some(format!("{name}-value")))
                .unwrap();
        assert_eq!(
            sent.keys().map(String::as_str).collect::<Vec<_>>(),
            ["API_TOKEN", "FACTORY_DEV", "LATER", "OPENAI_MODEL"]
        );
        assert!(sent
            .iter()
            .all(|(name, value)| *value == format!("{name}-value")));
    }
}
