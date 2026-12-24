use super::*;

pub(super) fn model_resources_with_catalog(
    categories: &BTreeSet<String>,
    pack: bool,
    has_catalog: bool,
    tenant_bounded: bool,
) -> Vec<&'static str> {
    let mut resources = Vec::new();
    if agent_command_exposed(categories) {
        resources.push("agent");
    }
    if has_catalog {
        resources.push("context");
    }
    for (category, resource) in [
        ("tools", "tools"),
        ("tools", "datastore"),
        ("tools", "skill"),
        ("tools", "page"),
        ("tools", "source"),
        ("tools", "agent-target"),
        ("profile", "profile"),
        ("profile", "execution"),
        ("profile", "sampling"),
        ("profile", "retry-policy"),
        ("profile", "compaction"),
        ("backend", "backend"),
        ("mcp_service", "mcp-service"),
        ("automation", "automation"),
        ("automation", "task"),
        ("automation", "trigger"),
        ("automation", "schedule"),
        ("automation", "event-source"),
    ] {
        if resource == "agent-target" && tenant_bounded {
            continue;
        }
        if categories.contains(category) {
            resources.push(resource);
        }
    }
    if pack {
        resources.push("pack");
        if !resources.contains(&"page") {
            resources.push("page");
        }
    }
    if categories.contains("policy") {
        resources.push("policy");
    }
    if pack || categories.contains("tools") {
        resources.push("plugin");
        resources.push("ux");
    }
    if !categories.is_empty() {
        resources.push("cleanup");
        resources.push("batch");
    }
    if categories.contains("tools") && !tenant_bounded {
        resources.push("discovery");
    }
    if categories.contains("node") {
        resources.push("validate");
    }
    resources
}

/// Lean `SelfConfig.TenantToolsCeiling.effectiveAgentCatalogExposure`:
/// - Node-tier actors require the explicit `"node"` catalog category.
/// - Tenant-bounded actors (`TenantEngineer`) never hold `"node"`, so they
///   receive tenant-scoped agent-catalog exposure iff they hold `"agent"` AND
///   native ACP confirms `tenants#manage_agents`.
pub(super) fn effective_agent_catalog_exposure(
    has_node_category: bool,
    has_agent_category: bool,
    tenant_bounded: bool,
    holds_tenant_catalog_acp: bool,
) -> bool {
    has_node_category || (tenant_bounded && has_agent_category && holds_tenant_catalog_acp)
}

pub(super) fn agent_command_exposed(categories: &BTreeSet<String>) -> bool {
    categories.contains("node") || categories.contains("agent")
}

/// The agent catalog grant: manages Agents on the node and reaches foreign configuration.
const CATALOG_CATEGORY: &str = "node";
/// The self-config category of an Agent document and its Contexts; foreign edits of it need only the catalog.
const AGENT_CATEGORY: &str = "agent";

/// Whose configuration an edit touches (`SelfConfig.Scope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfigScope {
    Own,
    Foreign,
}

/// `SelfConfig.scopeOf`: a shared document is foreign even when the invoking Agent selects it.
pub(super) fn config_scope(invoking_agent: &str, target_agent: &str, shared: bool) -> ConfigScope {
    if target_agent == invoking_agent && !shared {
        ConfigScope::Own
    } else {
        ConfigScope::Foreign
    }
}

/// `SelfConfig.requiredCategories`.
fn required_categories(category: &str, scope: ConfigScope) -> Vec<&str> {
    match scope {
        ConfigScope::Own => vec![category],
        ConfigScope::Foreign if category == AGENT_CATEGORY => vec![CATALOG_CATEGORY],
        ConfigScope::Foreign => vec![CATALOG_CATEGORY, category],
    }
}

/// Single production owner for observing whether native DefraDB ACP confirms
/// `tenants#manage_agents` for a tenant-bounded agent holding `"agent"` without
/// `"node"`.
pub(crate) async fn observe_tenant_catalog_acp(
    node: &std::sync::Arc<defra_node::Node>,
    node_did: &str,
    actor_did: Option<&str>,
    categories: &BTreeSet<String>,
    tenant_bounded: bool,
) -> anyhow::Result<bool> {
    if !tenant_bounded || categories.contains("node") || !categories.contains("agent") {
        return Ok(false);
    }
    let Some(actor) = actor_did.and_then(|did| identity::Did::new(did).ok()) else {
        return Ok(false);
    };
    match gents_store::identity::observe_agent_admission(node, node_did, &actor, &[]).await {
        Ok(facts) => Ok(facts.catalog),
        Err(error) if gents_store::config_client::is_transient_store_failure_in(&error) => {
            Err(anyhow::Error::new(error)
                .context("observing tenant catalog ACP for self-configuration tool surface"))
        }
        Err(_) => Ok(false),
    }
}

/// `SelfConfig.mayEdit` composed with
/// `TenantToolsCeiling.effectiveAgentCatalogExposure`: the single production
/// scope check called by `ensure_config_scope`.
pub(super) fn may_edit_with_catalog(
    categories: &BTreeSet<String>,
    category: &str,
    scope: ConfigScope,
    has_catalog: bool,
) -> bool {
    required_categories(category, scope).iter().all(|required| {
        if *required == CATALOG_CATEGORY {
            has_catalog
        } else {
            categories.contains(*required)
        }
    })
}

/// `SelfConfig.mayCreateAgent`.
#[cfg(test)]
pub(super) fn may_create_agent(categories: &BTreeSet<String>) -> bool {
    categories.contains(CATALOG_CATEGORY)
}

impl ConfigCommandTool {
    pub(super) fn ensure_resource(&self, resource: &str) -> Result<()> {
        let category = match resource {
            "mcp-service" => "mcp_service",
            other => other,
        };
        anyhow::ensure!(
            self.categories.contains(category),
            "{resource} configuration is not granted; enabled resources: {}",
            self.enabled_resources().join(", ")
        );
        Ok(())
    }

    /// Gates configuration access to `agent_did` (already resolved). An own
    /// document needs its category; a foreign one needs the catalog, plus the
    /// category unless the document is an Agent. `category` None is an
    /// effective read, which needs only the catalog for a foreign Agent. A
    /// Context or Tools selected by several Agents is gated separately by
    /// `ops::guard_shared_authority_in_txn`, which also requires the catalog.
    pub(super) fn ensure_config_scope(
        &self,
        category: Option<&str>,
        agent_did: &str,
    ) -> Result<()> {
        let scope = config_scope(self.core.agent_did(), agent_did, false);
        let has_catalog = self.holds_catalog_grant();
        if scope == ConfigScope::Foreign {
            anyhow::ensure!(
                has_catalog,
                "configuration of another agent requires the agent catalog grant (category node)"
            );
        }
        let Some(category) = category else {
            return Ok(());
        };
        let permitted = may_edit_with_catalog(&self.categories, category, scope, has_catalog);
        anyhow::ensure!(
            permitted,
            "{category} configuration is not granted; enabled resources: {}",
            self.enabled_resources().join(", ")
        );
        Ok(())
    }

    pub(super) fn ensure_agent_catalog(
        &self,
        operation: &str,
        _agent_did: Option<&str>,
    ) -> Result<()> {
        anyhow::ensure!(
            agent_command_exposed(&self.categories),
            "agent {operation} is not exposed"
        );
        Ok(())
    }
}

#[cfg(test)]
mod creation_exposure_tests {
    use super::*;

    #[test]
    fn modeled_agent_creation_exposure_controls_the_command() {
        gents_lean_vocab::families::node_provisioning_agent_creation_exposure::replay(|i| {
            let mut categories = BTreeSet::new();
            if i.node_category {
                categories.insert("node".to_owned());
            }
            if i.agent_category {
                categories.insert("agent".to_owned());
            }
            agent_command_exposed(&categories)
        });
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;
    use crate::surface::{ResolvedToolSelection, ToolPolicySurface};
    use gents_lean_vocab::families::contracts_self_config_scope::{
        GroupOutput, PresetOutput, ScopeOutput,
    };

    fn categories(names: &[String]) -> BTreeSet<String> {
        names.iter().cloned().collect()
    }

    fn sorted(names: &[&str]) -> Vec<String> {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn effective(enabled: bool, categories: Option<Vec<String>>) -> BTreeSet<String> {
        ToolPolicySurface::from_selection(
            &ResolvedToolSelection {
                enable_self_config: enabled,
                self_config_categories: categories,
                ..Default::default()
            },
            &Default::default(),
        )
        .self_config_category_set()
    }

    fn preset() -> PresetOutput {
        let preset = crate::builtin::self_config::engineer_self_config();
        let enabled = preset.enable_self_config == Some(true);
        let granted = effective(enabled, preset.self_config_categories);
        PresetOutput {
            enabled,
            edits_own_tools: may_edit_with_catalog(
                &granted,
                "tools",
                ConfigScope::Own,
                granted.contains(CATALOG_CATEGORY),
            ),
            creates_agents: may_create_agent(&granted),
            effective: granted.into_iter().collect(),
        }
    }

    #[test]
    fn contracts_self_config_scope_matches_lean() {
        gents_lean_vocab::families::contracts_self_config_scope::replay(|i| ScopeOutput {
            categories: sorted(&gents_documents::patch::SELF_CONFIG_CATEGORIES),
            default_categories: sorted(&gents_documents::patch::DEFAULT_SELF_CONFIG_CATEGORIES),
            allowed: i
                .edit
                .iter()
                .map(|case| {
                    let scope = match case.scope.as_str() {
                        "own" => ConfigScope::Own,
                        "foreign" => ConfigScope::Foreign,
                        other => panic!("unknown scope {other}"),
                    };
                    let cats = categories(&case.categories);
                    may_edit_with_catalog(
                        &cats,
                        &case.category,
                        scope,
                        cats.contains(CATALOG_CATEGORY),
                    )
                })
                .collect(),
            groups: i
                .groups
                .iter()
                .map(|group| {
                    let granted = effective(group.enabled, group.categories.clone());
                    GroupOutput {
                        may_create_agent: may_create_agent(&granted),
                        effective: granted.into_iter().collect(),
                    }
                })
                .collect(),
            scope: i
                .scope_of
                .iter()
                .map(|case| {
                    match config_scope(&case.invoking_agent, &case.target_agent, case.shared) {
                        ConfigScope::Own => "own".to_owned(),
                        ConfigScope::Foreign => "foreign".to_owned(),
                    }
                })
                .collect(),
            engineer: preset(),
        });
    }

    #[test]
    fn effective_agent_catalog_exposure_matches_lean() {
        gents_lean_vocab::families::self_config_tenant_tools_ceiling_effective_agent_catalog_exposure::replay(|i| {
            effective_agent_catalog_exposure(
                i.has_node_category,
                i.has_agent_category,
                i.tenant_bounded,
                i.holds_tenant_catalog_acp,
            )
        });
    }

    #[test]
    fn model_resources_contains_no_duplicates_when_pack_and_tools_granted() {
        let granted: BTreeSet<String> = [
            "node",
            "agent",
            "tools",
            "profile",
            "backend",
            "mcp_service",
            "automation",
            "policy",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let resources = model_resources_with_catalog(&granted, true, true, false);
        let unique: BTreeSet<&str> = resources.iter().copied().collect();
        assert_eq!(
            resources.len(),
            unique.len(),
            "duplicate entries in model_resources: {resources:?}"
        );
        assert!(unique.contains("ux"));
        assert!(unique.contains("pack"));
        assert!(unique.contains("plugin"));
        assert!(unique.contains("agent-target"));
        assert!(unique.contains("discovery"));
    }

    #[test]
    fn model_resources_hides_agent_target_and_discovery_when_tenant_bounded() {
        let granted: BTreeSet<String> = ["agent", "tools", "automation", "policy"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let node_resources = model_resources_with_catalog(&granted, false, true, false);
        assert!(
            node_resources.contains(&"agent-target") && node_resources.contains(&"discovery"),
            "non-tenant agent with tools category should see agent-target and discovery: {node_resources:?}"
        );
        let tenant_resources = model_resources_with_catalog(&granted, false, true, true);
        assert!(
            !tenant_resources.contains(&"agent-target"),
            "tenant-bounded agent must not be advertised agent-target: {tenant_resources:?}"
        );
        assert!(
            !tenant_resources.contains(&"discovery"),
            "tenant-bounded agent must not be advertised discovery: {tenant_resources:?}"
        );
        assert!(tenant_resources.contains(&"tools"));
        assert!(tenant_resources.contains(&"datastore"));
    }
}
