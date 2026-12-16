//! Leaves a core pack on the Engineer as a Lean `Pack.CorePacks.Wiring`
//! says, installing it first from the release's archive: the one owner
//! behind `gents init`, `gents config pack starter --enable` and an eval
//! trial's core packs.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use gents_pack::pack::core_packs::{self, Origin, Wiring};
use gents_pack::pack::plugin_wire::WireSigners;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;
use serde_json::{json, Value};

/// The core pack archives a build carries, as `(coordinate, .pack bytes)`:
/// `gents_core_packs::archives()` for the runtime itself.
pub type Archives<'a> = &'a [(&'a str, &'a [u8])];

/// Who consents to what a core pack grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    /// The consent Lean `approvalRequired` names for an archive the release
    /// carries: installing Gents, or setting up an eval trial's node.
    Init,
    /// The user named the pack to enable.
    Explicit,
}

/// Loads the node's runtime identity, which holds the Engineer's agent key.
/// Only installing a pack calls it: re-applying an installed one never reads
/// the key.
pub type RuntimeIdentity<'a> = &'a (dyn Fn() -> Result<Arc<dyn NodeIdentity>> + Send + Sync);

/// The node a core pack is left on, held open by the caller: its store
/// `access` as the node's init User, the `home` whose pack and plugin store
/// that node reads, the Engineer, and what the layers above supply.
pub struct CorePackTarget<'a> {
    pub access: &'a ConfigAccess,
    pub owner: &'a str,
    pub home: &'a Path,
    pub engineer: &'a str,
    pub runtime: RuntimeIdentity<'a>,
    /// Who signs the wire of the pack's plugins and skills.
    pub signers: WireSigners,
    pub registry: Option<&'a str>,
    /// The call that enables the pack, named when consent is missing.
    pub enable_with: String,
}

/// The archive of the pack `coordinate` that `archives` carries.
pub fn release_archive<'a>(archives: Archives<'a>, coordinate: &str) -> Option<&'a [u8]> {
    archives
        .iter()
        .find(|(carried, _)| *carried == coordinate)
        .map(|(_, bytes)| *bytes)
}

pub fn not_carried(coordinate: &str) -> String {
    format!("this build carries no {coordinate} archive; a build made with `make core-packs` does")
}

/// The archive one core pack is left from: the home's installed copy, or
/// the release's, imported into the home's pack store. Resolved from the
/// home's files alone, before the caller opens the node's store.
pub struct CorePackSource {
    coordinate: String,
    installed: bool,
    origin: Origin,
    source: gents_pack::pack::resolved_pack::ResolvedPack,
    requested: Value,
}

impl CorePackSource {
    /// The resolved pack archive loaded from the release or home store.
    pub fn resolved_pack(&self) -> &gents_pack::pack::resolved_pack::ResolvedPack {
        &self.source
    }
}

pub async fn resolve(
    home: &Path,
    coordinate: &str,
    archives: Archives<'_>,
    registry: Option<&str>,
) -> Result<CorePackSource> {
    let installed = gents_pack::pack::read_home_install_record(home, coordinate)?;
    let (digest, origin) = match &installed {
        Some(record) => (record.digest.clone(), Origin::Other),
        None => {
            let bytes = release_archive(archives, coordinate)
                .with_context(|| not_carried(coordinate))?
                .to_vec();
            let store = home.to_owned();
            let stored = nuclei::task::spawn_blocking(move || {
                gents_pack::pack::store::PackStore::new(&store).import(bytes.as_slice(), None)
            })
            .await?;
            anyhow::ensure!(
                stored.header.coordinate == coordinate,
                "the release's archive for {coordinate} is {}",
                stored.header.coordinate
            );
            (stored.header.digest, Origin::Release)
        }
    };
    let source =
        gents_pack::pack::resolved_pack::resolve_pack_source(&digest, registry, home).await?;
    let requested = gents_pack::pack::plugin_wire::requested_authority(source.manifest(), &[])?;
    Ok(CorePackSource {
        coordinate: coordinate.to_owned(),
        installed: installed.is_some(),
        origin,
        source,
        requested,
    })
}

/// Leaves the resolved pack on `target`'s Engineer as `wiring` says,
/// installing it as the Engineer first when the home lacks it.
pub async fn apply(
    target: &CorePackTarget<'_>,
    resolved: &CorePackSource,
    wiring: Wiring,
    consent: Consent,
) -> Result<Value> {
    let CorePackTarget {
        access,
        owner,
        home,
        engineer,
        ..
    } = *target;
    let CorePackSource {
        ref coordinate,
        installed,
        origin,
        ref source,
        ref requested,
    } = *resolved;
    let coordinate = coordinate.as_str();
    let root_agents = gents_pack::pack::listed_root_agents(source, owner)?;
    let grants =
        requested.as_array().is_some_and(|asks| !asks.is_empty()) || !root_agents.is_empty();
    anyhow::ensure!(
        consent == Consent::Explicit || !core_packs::approval_required(origin, grants),
        "{coordinate} is installed from outside this release and grants what init does not consent to. Enable it with: {}",
        target.enable_with
    );
    if !installed {
        if access.actor_did().is_some() {
            access
                .transact_signed_conflict_rebuild("core_packs.provision_engineer", |txn| {
                    Box::pin(async move {
                        gents_documents::provision_admin_engineer(txn, owner, engineer).await
                    })
                })
                .await
                .with_context(|| {
                    format!("provisioning Engineer {engineer:?} before installing {coordinate}")
                })?;
            let engineer_did = identity::Did::new(engineer)?;
            gents_store::identity::GrantSet::for_recipient(
                gents_store::identity::Recipient::DefaultAgent,
            )
            .grant_direct(access, &engineer_did)
            .await
            .with_context(|| {
                format!(
                    "granting policy delegation to Engineer {engineer:?} before installing {coordinate}"
                )
            })?;
        }
        let profile = agent_identity_row(access, owner, engineer)
            .await?
            .agent
            .inference_profile_id;
        let slots: Vec<String> = source
            .manifest()
            .metadata
            .inference_slots
            .iter()
            .filter(|slot| !slot.optional)
            .map(|slot| format!("{}={profile}", slot.name))
            .collect();
        let overwrite = consent == Consent::Explicit
            && all_existing_documents_owned_by_pack(access, owner, coordinate, source).await?;
        let moved_pins = if consent == Consent::Explicit {
            move_dangling_plugin_pins(access, owner, home, source).await?
        } else {
            Vec::new()
        };
        let installed_result = install_as_engineer(
            engineer_config(target).await?.as_ref(),
            &format!("{coordinate}@{}", source.manifest().version),
            source.digest(),
            &slots,
            overwrite,
        )
        .await;
        if let Err(error) = installed_result {
            if !moved_pins.is_empty() {
                if let Err(restore_err) = restore_plugin_pins(access, owner, &moved_pins).await {
                    tracing::warn!(
                        coordinate,
                        error = %gents_protocol::error_chain::ErrorChain(restore_err.as_ref()),
                        "failed to restore moved plugin pins after starter pack install failure"
                    );
                }
            }
            return Err(error);
        }
    }
    // The Engineer installed the pack, so its rootless Tools took the
    // Engineer's root and its record says which; the grant goes to the
    // agents its archive lists there, and no others.
    let shown: Vec<(String, String)> = root_agents
        .iter()
        .map(|agent| (agent.coordinate.clone(), agent.agent.clone()))
        .collect();
    // DefraDB admits a WorkspaceRoot reader only for an enabled Agent of
    // the root's Node, so an enable turns the agents on before their
    // grant and back off when it fails.
    if wiring.agents_active {
        set_pack_agents_active(access, owner, coordinate, true)
            .await
            .with_context(|| {
                format!("{coordinate} is installed, but its agents were not turned on")
            })?;
    }
    let supplied = gents_pack::pack::installer_tool_root(access, owner, Some(engineer)).await?;
    let readers = gents_tools::surface::grant_pack_root_readers(
        access,
        owner,
        &[coordinate.to_owned()],
        &shown,
        supplied.as_deref(),
        wiring.root_readers,
    )
    .await
    .with_context(|| {
        format!("{coordinate} is installed, but its agents were not granted their tool root")
    })?;
    if wiring.root_readers {
        if let Some(failed) = readers.iter().find(|reader| reader["failed"].is_string()) {
            if wiring.agents_active {
                set_pack_agents_active(access, owner, coordinate, false).await?;
            }
            anyhow::bail!(
                "{}. Enable {coordinate} again, or grant it with: {}",
                failed["failed"].as_str().unwrap_or_default(),
                failed["next"].as_str().unwrap_or_default()
            );
        }
    }
    let wired = if wiring.wired && !source.manifest().metadata.plugins.is_empty() {
        gents_pack::pack::plugin_wire::wire_pack_batch(
            access,
            owner,
            home,
            gents_pack::pack::plugin_wire::SentPack {
                archive: source,
                approval: None,
            },
            &[engineer.to_owned()],
            gents_pack::pack::plugin_wire::WireBatchOptions {
                tool_calls_consent: wiring.tool_calls,
                preview: false,
            },
            target.signers.clone(),
        )
        .await
        .with_context(|| {
            format!("{coordinate} is installed, but it was not wired into the Engineer")
        })?
    } else {
        Vec::new()
    };
    let dynamic_enabled = if wiring.consent_dynamic {
        gents_pack::pack::plugin_wire::enable_pack_dynamic(
            access,
            owner,
            home,
            engineer,
            coordinate,
            source.digest(),
            target.signers.held_user.clone(),
        )
        .await
        .with_context(|| {
            format!(
                "{coordinate} is installed and wired, but its dynamic scripts were not enabled; enabling it again is safe: {}",
                target.enable_with
            )
        })?
    } else {
        Vec::new()
    };
    let skills = if wiring.wired {
        gents_pack::pack::plugin_wire::attach_pack_skills(
            access,
            owner,
            home,
            engineer,
            coordinate,
            source.digest(),
            target.signers.held_user.clone(),
        )
        .await
        .with_context(|| {
            format!("{coordinate} is installed, but its skills were not attached to the Engineer")
        })?
    } else {
        Vec::new()
    };
    let agents = set_pack_agents_active(access, owner, coordinate, wiring.agents_active)
        .await
        .with_context(|| {
            format!("{coordinate} is installed, but its agents were not left as enabling says")
        })?;
    Ok(json!({
        "pack": coordinate,
        "version": source.manifest().version,
        "digest": source.digest(),
        "wiring": wiring,
        "granted_permissions": requested,
        "wired": wired,
        "dynamic_enabled": dynamic_enabled,
        "skills": skills,
        "host_tool_roots": readers,
        "agents": agents,
    }))
}

/// The agents the installed pack `coordinate` ships, each with whether it is
/// enabled.
pub async fn pack_agents(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
) -> Result<Vec<(String, bool)>> {
    let mut agents = Vec::new();
    for (collection, agent_did) in
        gents_pack::pack::installed_pack_documents(access, owner, coordinate).await?
    {
        if collection != gents_store::collection::Collection::Agent {
            continue;
        }
        let enabled = access
            .read_view(
                &gents_documents::views::agents::AgentList::new(owner)
                    .agent_did(&agent_did)
                    .limit(1),
            )
            .await?
            .first()
            .with_context(|| format!("{coordinate} lists agent {agent_did}, which is missing"))?
            .agent
            .enabled;
        agents.push((agent_did, enabled));
    }
    Ok(agents)
}

/// Enables or disables every agent the installed pack `coordinate` ships, as
/// Lean `Wiring.agentsActive` says, through the agent operation every front
/// end uses. Returns `[{agent, enabled}]`.
pub async fn set_pack_agents_active(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
    active: bool,
) -> Result<Vec<Value>> {
    let mut agents = Vec::new();
    for (agent_did, enabled) in pack_agents(access, owner, coordinate).await? {
        if enabled != active {
            gents_session::operations::agent::edit(
                access,
                owner,
                &agent_did,
                &gents_protocol::operations::agent::AgentEdit {
                    enabled: Some(active),
                    ..Default::default()
                },
            )
            .await?;
        }
        agents.push(json!({"agent": agent_did, "enabled": active}));
    }
    Ok(agents)
}

/// Installs `package` at `digest` through the Engineer's `config` tool, so the pack's
/// documents are the Engineer's: it reads them, references them and removes
/// the pack again. The consent to what the plugins ask for is the caller's;
/// the Engineer's pack authority is what grants it (Lean
/// `installerProvenance`), so the install records `operator`. Each required
/// inference slot is bound to the Engineer's own profile, deferred while its
/// backend is disabled (Lean `Pack.CorePacks.slotBinding`).
async fn install_as_engineer(
    config: &dyn gents_loop::tool::ToolDyn,
    package: &str,
    digest: &str,
    slots: &[String],
    overwrite: bool,
) -> Result<Value> {
    let mut argv = vec!["pack", "install", package, "--digest", digest];
    for slot in slots {
        argv.extend(["--inference-slot", slot.as_str()]);
    }
    let payload = if overwrite {
        json!({ "argv": argv, "options": { "edited": "overwrite" } })
    } else {
        json!({ "argv": argv })
    };
    let receipt = config
        .call(
            payload.to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    serde_json::from_str(&receipt).context("the Engineer's install receipt is not JSON")
}

/// Returns `true` when at least one document authored by `source` already
/// exists on `owner` and every such existing document carries the pack origin
/// tag `gents:pack:<coordinate>` (e.g. from `config export` -> `config apply`).
/// If any existing document belongs to the user or another pack, returns
/// `false` so the installer refuses and names the exact conflicting document.
async fn all_existing_documents_owned_by_pack(
    access: &ConfigAccess,
    owner: &str,
    coordinate: &str,
    source: &gents_pack::pack::resolved_pack::ResolvedPack,
) -> Result<bool> {
    let Some(config_path) = source.manifest().config.as_deref() else {
        return Ok(false);
    };
    let bytes = source.archive().asset(config_path)?;
    let authored: Value = serde_json::from_slice(bytes)
        .with_context(|| format!("decoding {config_path} from {coordinate}"))?;
    let mut ids = Vec::new();
    for collection in gents_store::collection::Collection::ALL {
        let Some(dir) = collection.dir_name() else {
            continue;
        };
        let Some(rows) = authored.get(dir).and_then(Value::as_array) else {
            continue;
        };
        for row in rows {
            if let Some(id) = row
                .get(collection.unique_field())
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
            {
                ids.push((collection, id.to_owned()));
            }
        }
    }
    if ids.is_empty() {
        return Ok(false);
    }
    let ids = &ids;
    access
        .transact_readonly("core_packs.check_imported_origin", |txn| {
            Box::pin(async move {
                let mut found_existing = false;
                for (collection, id) in ids {
                    let Some((_, live)) = gents_documents::read_desired_state_record_in_txn(
                        txn,
                        *collection,
                        owner,
                        id,
                    )
                    .await?
                    else {
                        continue;
                    };
                    found_existing = true;
                    let tags: Vec<String> = live
                        .get("tags")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    let owned = matches!(
                        gents_documents::pack_origin::pack_origin_from_tags(&tags),
                        Ok(Some(origin)) if origin == coordinate
                    );
                    if !owned {
                        return Ok::<_, anyhow::Error>(false);
                    }
                }
                Ok(found_existing)
            })
        })
        .await
}

struct MovedToolsPin {
    tools_id: String,
    previous_integrations: Value,
}

/// Moves dangling imported plugin pins on `owner` to the digests `source` is
/// about to install, returning the previous `integrations` per updated Tools
/// document so they can be restored if installation fails. A pin whose plugin
/// is already installed at that pinned digest in `home` is left untouched so
/// real version conflicts still surface.
async fn move_dangling_plugin_pins(
    access: &ConfigAccess,
    owner: &str,
    home: &Path,
    source: &gents_pack::pack::resolved_pack::ResolvedPack,
) -> Result<Vec<MovedToolsPin>> {
    let replacements = gents_pack::pack::plugin_lifecycle::published_digests(source.archive())?;
    if replacements.is_empty() {
        return Ok(Vec::new());
    }
    let conflicts = gents_pack::pack::plugin_pin_conflicts(access, owner, &replacements).await?;
    let mut edits: std::collections::BTreeMap<String, (Value, Value)> = Default::default();
    for conflict in conflicts {
        let Some((namespace, name)) = conflict.plugin.split_once('/') else {
            continue;
        };
        let installed_at_pin = gents_pack::plugin::store::read_record(home, namespace, name)
            .ok()
            .is_some_and(|record| record.digest == conflict.pin);
        if installed_at_pin {
            continue;
        }
        edits
            .entry(conflict.tools)
            .or_insert((conflict.integrations, conflict.previous_integrations));
    }
    if edits.is_empty() {
        return Ok(Vec::new());
    }
    let edits_ref = &edits;
    access
        .transact_signed_conflict_rebuild("core_packs.reconcile_imported_pins", |txn| {
            Box::pin(async move {
                for (tools_id, (moved, _)) in edits_ref {
                    write_tools_integrations_in_txn(txn, owner, tools_id, moved).await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await?;
    Ok(edits
        .into_iter()
        .map(|(tools_id, (_, previous_integrations))| MovedToolsPin {
            tools_id,
            previous_integrations,
        })
        .collect())
}

async fn restore_plugin_pins(
    access: &ConfigAccess,
    owner: &str,
    moved: &[MovedToolsPin],
) -> Result<()> {
    access
        .transact_signed_conflict_rebuild("core_packs.restore_imported_pins", |txn| {
            Box::pin(async move {
                for entry in moved {
                    write_tools_integrations_in_txn(
                        txn,
                        owner,
                        &entry.tools_id,
                        &entry.previous_integrations,
                    )
                    .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
}

async fn write_tools_integrations_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    tools_id: &str,
    integrations: &Value,
) -> Result<()> {
    let Some((_, live)) = gents_documents::read_desired_state_record_in_txn(
        txn,
        gents_store::collection::Collection::Tools,
        owner,
        tools_id,
    )
    .await?
    else {
        return Ok(());
    };
    let mut updated: gents_documents::Tools =
        serde_json::from_value(gents_documents::strip_tenant_metadata(&live))?;
    updated.integrations = serde_json::from_value(integrations.clone())?;
    let plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Tools,
            add: serde_json::to_value(&updated)?,
            update: serde_json::to_value(&updated)?,
        },
    ])?;
    gents_documents::apply_desired_state_plan(
        txn,
        &plan,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await?;
    Ok(())
}

async fn agent_identity_row(
    access: &ConfigAccess,
    owner: &str,
    agent_did: &str,
) -> Result<gents_documents::views::agents::AgentRow> {
    access
        .read_view(
            &gents_documents::views::agents::AgentList::new(owner)
                .agent_did(agent_did)
                .limit(1),
        )
        .await?
        .into_iter()
        .next()
        .with_context(|| format!("agent {agent_did:?} missing for {owner:?}"))
}

/// The Agent document's identity binding, read as the node that owns it.
pub async fn agent_identity_binding(
    access: &ConfigAccess,
    owner: &str,
    agent_did: &str,
) -> Result<gents_protocol::agent_identity::AgentIdentityBinding> {
    Ok(agent_identity_row(access, owner, agent_did)
        .await?
        .agent
        .identity_binding())
}

/// The config tool as the runtime gives it to the Engineer, with the grants
/// its own Tools hold. `target.access` holds the home's node.
pub async fn engineer_config(
    target: &CorePackTarget<'_>,
) -> Result<Box<dyn gents_loop::tool::ToolDyn>> {
    use gents_tools::builtin::self_config;
    let CorePackTarget {
        access,
        owner,
        home,
        engineer,
        ..
    } = *target;
    let node = access
        .local_node()
        .context("a runtime is serving this home; ask its Engineer to install the pack")?
        .clone();
    let binding = agent_identity_binding(access, owner, engineer).await?;
    let runtime = (target.runtime)()?;
    let agent = gents_store::identity::resolve_agent_identity(runtime.as_ref(), &binding)?;
    let held = access
        .transact_readonly("cli.init.engineer_grants", |txn| {
            Box::pin(async move {
                gents_documents::load_agent_context_and_tools_in_txn(txn, owner, engineer).await
            })
        })
        .await?
        .1
        .and_then(|tools| tools.self_config)
        .context("the Engineer's Tools hold no self_config grant")?;
    self_config::build_runtime_self_config_tools(
        Arc::default(),
        node,
        agent,
        runtime,
        &gents_tools::surface::SelfConfigToolConfig {
            enabled: held.enable_self_config.unwrap_or(false),
            agent_did: engineer.to_owned(),
            categories: held
                .self_config_categories
                .unwrap_or_default()
                .into_iter()
                .collect(),
            no_lockout: held.self_config_no_lockout.unwrap_or(false),
            preview: held.self_config_preview.unwrap_or(false),
            enable_pack_install: held.enable_pack_install.unwrap_or(false),
            enable_pack_authority: held.enable_pack_authority.unwrap_or(false),
            registry_url: Some(gents_pack::pack::registry::resolve_registry_url_for_home(
                target.registry,
                Some(target.home),
            )),
            ..Default::default()
        },
        {
            let mut executor =
                gents_plugin_exec::executor::PluginExecutor::new(Some(home.to_owned()));
            if let Some(edge) = target
                .access
                .local_node()
                .and_then(|node| gents_store::edge_runtime::node_edge(node))
                .or_else(|| gents_protocol::graphql::process_edge().ok())
            {
                executor = executor.with_edge(edge);
            }
            Arc::new(executor)
        },
        Arc::new(gents_observe::triggers::task_run::TaskRuns),
    )
    .await?
    .into_iter()
    .find(|tool| tool.name() == gents_protocol::tool_names::CONFIG_TOOL_NAME)
    .context("the Engineer's Tools do not grant the config tool")
}
