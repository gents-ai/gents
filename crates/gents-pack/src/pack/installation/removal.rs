use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};

use gents_documents::{Agent, AgentContext, Tools};
use gents_store::config_client::ConfigRead;
use gents_store::graphql::escape_graphql_string;

/// Lean `Configuration.PluginRetirementObservation`: how the node's `Tools`
/// selections were observed before retiring plugins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginRetirementObservation {
    NoNode,
    Unobserved,
    Observed,
}

impl PluginRetirementObservation {
    pub fn parse(label: &str) -> Self {
        match label {
            "no_node" => Self::NoNode,
            "observed" => Self::Observed,
            _ => Self::Unobserved,
        }
    }
}

/// Lean `Configuration.PluginRetirementDecision`: whether retiring plugins is
/// allowed or why it was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginRetirementDecision {
    Allow,
    RefuseUnobserved,
    RefuseVisible,
    RefuseHidden,
}

impl PluginRetirementDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::RefuseUnobserved => "refuse_unobserved",
            Self::RefuseVisible => "refuse_visible",
            Self::RefuseHidden => "refuse_hidden",
        }
    }
}

/// Distinguishes a home with no node at all (`NoNode`, where no `Tools`
/// documents exist) from an initialized home (`Observed`, whose node must be
/// read) and partial/damaged/unreadable node state (`Unobserved`, which
/// refuses). Uses `symlink_metadata` and a directory read on `home` so I/O
/// errors and dangling symlinks never fail open as `NoNode`.
pub fn observe_home_node(home: &Path) -> PluginRetirementObservation {
    if std::fs::read_dir(home).is_err() {
        return PluginRetirementObservation::Unobserved;
    }
    let init_config = gents_store::local::home::init_config_path(home);
    match std::fs::symlink_metadata(&init_config) {
        Ok(meta) if meta.file_type().is_file() => return PluginRetirementObservation::Observed,
        Ok(_) => return PluginRetirementObservation::Unobserved,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return PluginRetirementObservation::Unobserved,
    }
    let markers = [
        gents_store::local::home::default_data_dir(home),
        home.join(gents_store::local::home::RUNTIME_STATE_FILE_NAME),
        gents_store::local::home::keys_dir(home),
    ];
    for marker in markers {
        match std::fs::symlink_metadata(&marker) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return PluginRetirementObservation::Unobserved,
        }
    }
    PluginRetirementObservation::NoNode
}

/// Lean `Configuration.droppedPackPlugins`: plugin names installed by a pack's
/// prior version that the new version no longer ships.
pub fn dropped_plugin_names(previous: &[String], next: &[String]) -> Vec<String> {
    previous
        .iter()
        .filter(|name| !next.contains(name))
        .cloned()
        .collect()
}

/// Lean `Configuration.decidePluginRetirement`.
pub fn decide_plugin_retirement(
    observation: PluginRetirementObservation,
    visible_references: &[String],
    hidden_references: &[String],
    removed: &[String],
) -> PluginRetirementDecision {
    if removed.is_empty() {
        return PluginRetirementDecision::Allow;
    }
    match observation {
        PluginRetirementObservation::NoNode => PluginRetirementDecision::Allow,
        PluginRetirementObservation::Unobserved => PluginRetirementDecision::RefuseUnobserved,
        PluginRetirementObservation::Observed => {
            if visible_references
                .iter()
                .any(|reference| removed.contains(reference))
            {
                PluginRetirementDecision::RefuseVisible
            } else if hidden_references
                .iter()
                .any(|reference| removed.contains(reference))
            {
                PluginRetirementDecision::RefuseHidden
            } else {
                PluginRetirementDecision::Allow
            }
        }
    }
}

/// Lean `Configuration.decidePluginUpdateRetirement`.
pub fn decide_plugin_update_retirement(
    observation: PluginRetirementObservation,
    visible_references: &[String],
    hidden_references: &[String],
    previous_plugins: &[String],
    next_plugins: &[String],
) -> PluginRetirementDecision {
    let dropped = dropped_plugin_names(previous_plugins, next_plugins);
    decide_plugin_retirement(observation, visible_references, hidden_references, &dropped)
}

/// Lean `Configuration.hostedDocumentsReleaseAllowed`.
pub fn hosted_documents_release_allowed(
    authorized: bool,
    pack_removed: bool,
    plugins_unselected: bool,
    store_available: bool,
) -> bool {
    authorized && pack_removed && plugins_unselected && store_available
}

/// Check the surviving document graph before retiring plugin files (Lean
/// `Configuration.decidePluginRetirement`): the plugins retire unless a `Tools`
/// document on this node still selects one. Readable `Tools` are named in the
/// refusal; when running on the node that serves `owner`, unreadable `Tools`
/// are checked via the node's `runtime_reader` inventory and refused with a
/// node-scoped count without disclosing unreadable document IDs or agents.
/// Missing or malformed reads refuse removal, never establish non-use.
pub async fn ensure_plugins_unreferenced<R>(
    access: &R,
    owner: &str,
    removed: &BTreeSet<String>,
) -> Result<()>
where
    R: ConfigRead + ?Sized,
{
    let empty = BTreeSet::new();
    ensure_plugins_unreferenced_excluding(access, owner, removed, &empty, &empty).await
}

pub(crate) async fn ensure_plugins_unreferenced_excluding<R>(
    access: &R,
    owner: &str,
    removed: &BTreeSet<String>,
    excluded_agents: &BTreeSet<String>,
    excluded_tools: &BTreeSet<String>,
) -> Result<()>
where
    R: ConfigRead + ?Sized,
{
    if removed.is_empty() {
        return Ok(());
    }
    let removed_list: Vec<String> = removed.iter().cloned().collect();
    let empty = BTreeSet::new();
    let scan =
        selected_plugin_references_excluding(access, owner, &empty, &empty, Some(removed)).await?;
    let visible_plugins: Vec<String> = scan
        .references
        .iter()
        .map(|(_, _, reference, _)| reference.plugin.clone())
        .collect();
    if decide_plugin_retirement(
        PluginRetirementObservation::Observed,
        &visible_plugins,
        &[],
        &removed_list,
    ) == PluginRetirementDecision::RefuseVisible
    {
        let mut selecting = scan
            .references
            .into_iter()
            .filter(|(_, _, reference, _)| removed.contains(&reference.plugin))
            .map(|(agent, tools, reference, _)| (reference.plugin, agent, tools));
        if let Some((plugin, agent, tools)) = selecting.next() {
            let others = selecting
                .map(|(plugin, agent, tools)| {
                    format!("; Tools {tools:?} of agent {agent:?} selects {plugin}")
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<String>();
            anyhow::bail!(
                "cannot remove plugin {plugin}: agent {agent:?} still selects it through Tools {tools:?}{others}; remove that reference first with `gents config pack wire {plugin} --agent {agent} --remove --home <node-home>`"
            );
        }
    }
    let hidden = if let Some(runtime_access) = access.runtime_reader_access(owner) {
        let mut ignored_agents = excluded_agents.clone();
        ignored_agents.extend(scan.visible_agent_ids);
        let mut ignored_tools = excluded_tools.clone();
        ignored_tools.extend(scan.visible_clean_tools_ids);
        hidden_plugin_selection_counts(
            &runtime_access,
            owner,
            removed,
            &ignored_agents,
            &ignored_tools,
        )
        .await?
    } else {
        BTreeMap::new()
    };
    let hidden_plugins: Vec<String> = hidden.keys().cloned().collect();
    match decide_plugin_retirement(
        PluginRetirementObservation::Observed,
        &visible_plugins,
        &hidden_plugins,
        &removed_list,
    ) {
        PluginRetirementDecision::Allow => Ok(()),
        PluginRetirementDecision::RefuseHidden => {
            Err(super::PackRemovalError::HiddenPluginSelections { counts: hidden }.into())
        }
        PluginRetirementDecision::RefuseUnobserved | PluginRetirementDecision::RefuseVisible => {
            Err(super::PackRemovalError::NodeUnobserved.into())
        }
    }
}

/// Counts distinct `Tools` documents visible to the node's `runtime_reader`
/// that select each plugin in `removed`, excluding agents in `ignored_agents`
/// and `Tools` in `ignored_tools` (those deleted in the same transaction or
/// already proven clean by the caller's own read). Returns only per-plugin
/// counts, and maps read errors to `PackRemovalError::NodeUnobserved` so
/// unreadable `Tools` IDs, `AgentContext` IDs, agent DIDs and integrations are
/// never disclosed.
async fn hidden_plugin_selection_counts<R>(
    runtime_access: &R,
    owner: &str,
    removed: &BTreeSet<String>,
    ignored_agents: &BTreeSet<String>,
    ignored_tools: &BTreeSet<String>,
) -> Result<BTreeMap<String, usize>>
where
    R: ConfigRead + ?Sized,
{
    let scan = match selected_plugin_references_excluding(
        runtime_access,
        owner,
        ignored_agents,
        ignored_tools,
        None,
    )
    .await
    {
        Ok(scan) => scan,
        Err(error) => {
            tracing::warn!(
                owner,
                error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                "runtime inventory check failed while verifying hidden plugin selections"
            );
            return Err(super::PackRemovalError::NodeUnobserved.into());
        }
    };
    let mut by_plugin: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (_, tools_id, reference, _) in scan.references {
        if removed.contains(&reference.plugin) {
            by_plugin
                .entry(reference.plugin)
                .or_default()
                .insert(tools_id);
        }
    }
    Ok(by_plugin
        .into_iter()
        .map(|(plugin, tools)| (plugin, tools.len()))
        .collect())
}

pub(crate) async fn ensure_replaced_plugins_match<R>(
    access: &R,
    owner: &str,
    replacements: &BTreeMap<String, String>,
) -> Result<Option<String>>
where
    R: ConfigRead + ?Sized,
{
    Ok(plugin_pin_conflicts(access, owner, replacements)
        .await?
        .first()
        .map(|conflict| {
            format!(
                "cannot replace plugin {} with {}: agent {:?} selects pin {} through Tools {:?}",
                conflict.plugin, conflict.replacement, conflict.agent, conflict.pin, conflict.tools,
            )
        }))
}

/// A Tools document that selects a plugin, as far as the reading actor can see.
#[derive(Debug, Clone)]
pub struct PluginSelection {
    pub plugin: String,
    pub agent: String,
    pub tools: String,
    /// The selecting Tools' `integrations` without the named plugins.
    pub integrations: serde_json::Value,
}

/// The selections of `plugins` the reading actor can see. ACP filters the
/// read: a Tools the actor cannot read may still select one
/// (Lean `Configuration.pluginRetirementAllowed`).
pub async fn visible_plugin_selections<R>(
    access: &R,
    owner: &str,
    plugins: &BTreeSet<String>,
) -> Result<Vec<PluginSelection>>
where
    R: ConfigRead + ?Sized,
{
    let mut selections = Vec::new();
    for (agent, tools, reference, integrations) in selected_plugin_references(access, owner).await?
    {
        if !plugins.contains(&reference.plugin) {
            continue;
        }
        let mut remaining = integrations;
        if let Some(entries) = remaining.plugins.as_mut() {
            entries.retain(|entry| !plugins.contains(&entry.plugin));
        }
        selections.push(PluginSelection {
            plugin: reference.plugin,
            agent,
            tools,
            integrations: serde_json::to_value(&remaining)?,
        });
    }
    Ok(selections)
}

/// A selection whose pin refuses a plugin replacement
/// (Lean `Configuration.pluginReplacementSafe`).
#[derive(Debug, Clone)]
pub struct PluginPinConflict {
    pub plugin: String,
    pub replacement: String,
    pub agent: String,
    pub tools: String,
    pub pin: String,
    /// The selecting Tools' `integrations` with every replaced plugin's pin
    /// moved to its replacement: the value that lets the replacement through.
    pub integrations: serde_json::Value,
    /// The selecting Tools' `integrations` as they are now: what puts the
    /// pins back when the replacement does not install.
    pub previous_integrations: serde_json::Value,
}

/// Every selection pinned to a digest other than the one `replacements`
/// publishes for its plugin, in the order the references are read.
pub async fn plugin_pin_conflicts<R>(
    access: &R,
    owner: &str,
    replacements: &BTreeMap<String, String>,
) -> Result<Vec<PluginPinConflict>>
where
    R: ConfigRead + ?Sized,
{
    if replacements.is_empty() {
        return Ok(Vec::new());
    }
    let mut conflicts = Vec::new();
    for (agent, tools, reference, integrations) in selected_plugin_references(access, owner).await?
    {
        let (Some(replacement), Some(pin)) =
            (replacements.get(&reference.plugin), &reference.digest)
        else {
            continue;
        };
        if pin == replacement {
            continue;
        }
        let previous_integrations = serde_json::to_value(&integrations)?;
        let mut moved = integrations;
        for entry in moved.plugins.iter_mut().flatten() {
            if let Some(replacement) = replacements.get(&entry.plugin) {
                if entry.digest.is_some() {
                    entry.digest = Some(replacement.clone());
                }
            }
        }
        conflicts.push(PluginPinConflict {
            plugin: reference.plugin,
            replacement: replacement.clone(),
            agent,
            tools,
            pin: pin.clone(),
            integrations: serde_json::to_value(&moved)?,
            previous_integrations,
        });
    }
    Ok(conflicts)
}

type SelectedPluginReferences = Vec<(
    String,
    String,
    gents_documents::PluginToolRef,
    gents_documents::IntegrationTools,
)>;

struct SelectedPluginScan {
    references: SelectedPluginReferences,
    visible_agent_ids: BTreeSet<String>,
    visible_clean_tools_ids: BTreeSet<String>,
}

async fn selected_plugin_references<R>(access: &R, owner: &str) -> Result<SelectedPluginReferences>
where
    R: ConfigRead + ?Sized,
{
    let empty = BTreeSet::new();
    Ok(
        selected_plugin_references_excluding(access, owner, &empty, &empty, None)
            .await?
            .references,
    )
}

async fn selected_plugin_references_excluding<R>(
    access: &R,
    owner: &str,
    excluded_agents: &BTreeSet<String>,
    ignored_tools: &BTreeSet<String>,
    removed_filter: Option<&BTreeSet<String>>,
) -> Result<SelectedPluginScan>
where
    R: ConfigRead + ?Sized,
{
    let owner = escape_graphql_string(owner);
    let response = access.execute_read(&format!(r#"{{
        Agent(filter: {{node_did: {{_eq: "{owner}"}}}}) {{agent_did creation_nonce node_did context_id inference_profile_id}}
        AgentContext(filter: {{node_did: {{_eq: "{owner}"}}}}) {{context_id node_did tools_id}}
        Tools(filter: {{node_did: {{_eq: "{owner}"}}}}) {{tools_id node_did integrations}}
    }}"#)).await?;
    let agents: Vec<Agent> = serde_json::from_value(response["data"]["Agent"].clone())
        .context("reading agents before plugin removal")?;
    let contexts: Vec<AgentContext> =
        serde_json::from_value(response["data"]["AgentContext"].clone())
            .context("reading contexts before plugin removal")?;
    let tools: Vec<Tools> = serde_json::from_value(response["data"]["Tools"].clone())
        .context("reading Tools before plugin removal")?;
    let context_count = contexts.len();
    let tool_count = tools.len();
    let visible_agent_ids: BTreeSet<String> =
        agents.iter().map(|agent| agent.agent_did.clone()).collect();
    let visible_clean_tools_ids: BTreeSet<String> = match removed_filter {
        Some(removed) => tools
            .iter()
            .filter(|tool| {
                !tool
                    .integrations
                    .as_ref()
                    .and_then(|integrations| integrations.plugins.as_deref())
                    .unwrap_or_default()
                    .iter()
                    .any(|reference| removed.contains(&reference.plugin))
            })
            .map(|tool| tool.tools_id.clone())
            .collect(),
        None => BTreeSet::new(),
    };
    let contexts: BTreeMap<_, _> = contexts
        .iter()
        .map(|context| (&context.context_id, context))
        .collect();
    let tools: BTreeMap<_, _> = tools.iter().map(|tools| (&tools.tools_id, tools)).collect();
    anyhow::ensure!(
        contexts.len() == context_count,
        "ambiguous context IDs prevent plugin removal"
    );
    anyhow::ensure!(
        tools.len() == tool_count,
        "ambiguous Tools IDs prevent plugin removal"
    );
    let mut references = Vec::new();
    for agent in agents {
        if excluded_agents.contains(&agent.agent_did) {
            continue;
        }
        let Some(context_id) = agent.context_id.as_ref() else {
            continue;
        };
        let context = contexts.get(context_id).with_context(|| format!(
            "cannot verify plugin removal: agent {:?} references missing context {context_id:?}", agent.agent_did
        ))?;
        let Some(tools_id) = context.tools_id.as_ref() else {
            continue;
        };
        if ignored_tools.contains(tools_id) {
            continue;
        }
        let tools = tools.get(tools_id).with_context(|| format!(
            "cannot verify plugin removal: context {context_id:?} references missing Tools {tools_id:?}"
        ))?;
        for reference in tools
            .integrations
            .as_ref()
            .and_then(|integrations| integrations.plugins.as_deref())
            .unwrap_or_default()
        {
            references.push((
                agent.agent_did.clone(),
                tools.tools_id.clone(),
                reference.clone(),
                tools.integrations.clone().unwrap_or_default(),
            ));
        }
    }
    Ok(SelectedPluginScan {
        references,
        visible_agent_ids,
        visible_clean_tools_ids,
    })
}
