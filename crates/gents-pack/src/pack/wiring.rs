//! The one writer of an installed plugin's place in an agent's Tools and
//! Context. The operator's `gents config pack wire` and the config tool's
//! `pack wire` both read their inputs and apply them through this owner, each
//! inside its own actor's transaction.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde_json::Value;

use super::home_install::recorded_provenance;
use super::plugin_lifecycle::InstalledPlugin;
use super::{
    consent_tool_calls, installed_pack_documents, installed_pack_record, read_home_install,
    unwire_plugin, wire_plugin, InstalledVia, WireReport,
};
use gents_documents::{
    apply_desired_state_plan, load_agent_context_and_tools_in_txn,
    read_desired_state_documents_in_txn, read_desired_state_record_in_txn, stamp_tenant_metadata,
    validate_desired_state_plan, AgentContext, DesiredStateApplyDocument, DesiredStateApplyPlan,
    Tools,
};
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};

/// What a wiring plan takes of a node's word about the packs it reads.
pub trait Vouch: Sync {
    /// Refuses the `collection` `ids` the node records the plugin's own
    /// `pack` as having installed unless the caller vouches for each.
    fn own(&self, pack: &str, collection: Collection, ids: &[String]) -> Result<()>;
    /// Refuses the AgentTarget `ids` the node records `pack`, at the
    /// `installed` digest, as having installed unless the caller vouches for
    /// each; otherwise who installed it.
    fn target(&self, pack: &str, installed: Option<&str>, ids: &[String]) -> Result<InstalledVia>;
}

/// The node is the home's, so its own install records vouch for it.
struct HomeRecords<'a>(&'a std::path::Path);

impl Vouch for HomeRecords<'_> {
    fn own(&self, _pack: &str, _collection: Collection, _ids: &[String]) -> Result<()> {
        Ok(())
    }

    fn target(
        &self,
        pack: &str,
        _installed: Option<&str>,
        _ids: &[String],
    ) -> Result<InstalledVia> {
        let record = read_home_install(self.0, pack)?;
        Ok(recorded_provenance(
            record.and_then(|record| record.installed_via),
        ))
    }
}

/// One installed plugin's wiring into (or with `remove`, out of) `agent`'s
/// Tools and Context.
pub struct PluginWiring {
    pub owner: String,
    pub agent: String,
    pub plugin: InstalledPlugin,
    /// The Tools and Skill documents the plugin's own pack installed.
    pub tools_ids: Vec<String>,
    pub skill_ids: Vec<String>,
    /// (pack coordinate, the AgentTarget ids it ships, its provenance).
    pub targets_from: Vec<(String, Vec<String>, InstalledVia)>,
    pub remove: bool,
    /// Set when the node owner approved this plugin calling the agent's own
    /// tools: its selection is written with `tool_calls: true`.
    pub tool_calls_consent: bool,
    /// The caller's own command that shows why an agent's Tools or Context
    /// cannot be read, named when they cannot.
    pub next_step: String,
    pub reviewed: ReviewedJob,
}

#[derive(Debug, Clone, Default)]
pub enum ReviewedJob {
    #[default]
    Read,
    /// Its pack's Tools on the node, signed only when they carry the job
    /// the pack the caller approved yields (`Configuration.wireReviewedJob`);
    /// `None` when the approval could not derive it.
    Approved(Option<Option<gents_protocol::job::PluginJobSettings>>),
    /// The job the archive a preview installs yields, which its install
    /// writes to the node before the wire reads it.
    Archive(Option<gents_protocol::job::PluginJobSettings>),
}

/// What [`apply_batch`] does with the documents its plans leave.
#[derive(Debug, Clone, Copy)]
pub enum BatchWrite<'a> {
    Apply,
    /// Validates the write and makes none, beside the documents of a pack
    /// the preview installs first.
    Preview {
        installing: Option<&'a gents_documents::PackConfig>,
    },
}

impl PluginWiring {
    /// Reads what `plugin`'s pack and each `targets_from` pack installed, as
    /// `access`'s actor.
    pub async fn read(
        access: &ConfigAccess,
        owner: &str,
        home: &std::path::Path,
        agent: &str,
        plugin: InstalledPlugin,
        targets_from: &[String],
    ) -> Result<Self> {
        Self::read_with(
            access,
            owner,
            agent,
            plugin,
            targets_from,
            &HomeRecords(home),
        )
        .await
    }

    /// [`Self::read`] with what the node records of each pack checked by
    /// `vouch` instead of taken from a home's install records.
    pub async fn read_with(
        access: &ConfigAccess,
        owner: &str,
        agent: &str,
        plugin: InstalledPlugin,
        targets_from: &[String],
        vouch: &dyn Vouch,
    ) -> Result<Self> {
        let (mut tools_ids, mut skill_ids) = (Vec::new(), Vec::new());
        if let Some(pack) = plugin.owner_pack_coordinate.as_deref() {
            for (collection, id) in installed_pack_documents(access, owner, pack).await? {
                match collection {
                    Collection::Tools => tools_ids.push(id),
                    Collection::Skill => skill_ids.push(id),
                    _ => {}
                }
            }
            vouch.own(pack, Collection::Tools, &tools_ids)?;
            vouch.own(pack, Collection::Skill, &skill_ids)?;
        }
        let mut targets = Vec::new();
        for pack in targets_from {
            let (installed, documents) = installed_pack_record(access, owner, pack).await?;
            let target_ids: Vec<String> = documents
                .into_iter()
                .filter(|(collection, _)| *collection == Collection::AgentTarget)
                .map(|(_, id)| id)
                .collect();
            anyhow::ensure!(!target_ids.is_empty(), "{pack} ships no AgentTarget");
            let provenance = vouch.target(pack, installed.as_deref(), &target_ids)?;
            targets.push((pack.clone(), target_ids, provenance));
        }
        Ok(Self {
            owner: owner.to_owned(),
            agent: agent.to_owned(),
            plugin,
            tools_ids,
            skill_ids,
            targets_from: targets,
            remove: false,
            tool_calls_consent: false,
            next_step: String::new(),
            reviewed: ReviewedJob::Read,
        })
    }

    /// The published record of the installed plugin `namespace/name`, which
    /// [`Self::read`] wires.
    pub fn installed_plugin(
        home: &std::path::Path,
        namespace: &str,
        name: &str,
    ) -> Result<InstalledPlugin> {
        super::plugin_lifecycle::installed_plugin(home, namespace, name)
    }

    fn coordinate(&self) -> String {
        format!("{}/{}", self.plugin.namespace, self.plugin.name)
    }

    /// This wiring over `tools` and `context`, without writing.
    async fn wired(
        &self,
        txn: &ConfigApplyTxn<'_>,
        before: &Tools,
        context: &AgentContext,
    ) -> Result<(Tools, AgentContext, WireReport)> {
        let (mut tools, context, mut report) = if self.remove {
            unwire_plugin(
                before,
                context,
                &self.plugin,
                &self.skill_ids,
                &self.targets_from,
            )?
        } else {
            let job = match &self.reviewed {
                ReviewedJob::Read => self.reviewed_job(txn).await?,
                ReviewedJob::Archive(job) => job.clone(),
                ReviewedJob::Approved(approved) => {
                    let job = self.reviewed_job(txn).await?;
                    crate::pack::wire_subject::wire_reviewed_job(
                        approved.as_ref().map(Option::as_ref),
                        job.as_ref(),
                    )
                    .with_context(|| {
                        format!(
                            "the node's Tools carry a job for {} that the pack this device approved does not yield, so nothing is wired",
                            self.coordinate()
                        )
                    })?
                }
            };
            wire_plugin(
                before,
                context,
                &self.plugin,
                job.as_ref(),
                &self.skill_ids,
                &self.targets_from,
            )?
        };
        if self.tool_calls_consent && !self.remove {
            consent_tool_calls(&mut tools, &self.coordinate(), &mut report);
        }
        let listed = tools.hidden_tool_names.clone();
        let before_surface_tools = self.surface_tool_names(txn, before).await?;
        let after_surface_tools = if tools.datastore == before.datastore {
            before_surface_tools.clone()
        } else {
            self.surface_tool_names(txn, &tools).await?
        };
        tools.list_hidden_after_wiring_with_surface_tools(
            before,
            &before_surface_tools,
            &after_surface_tools,
        );
        report_presentation(&mut report, &listed, &tools.hidden_tool_names);
        tools.validate()?;
        Ok((tools, context, report))
    }

    async fn surface_tool_names(
        &self,
        txn: &ConfigApplyTxn<'_>,
        tools: &Tools,
    ) -> Result<Vec<String>> {
        let Some(ids) = tools
            .datastore
            .as_ref()
            .and_then(|datastore| datastore.datastore_tool_surface_ids.as_deref())
            .filter(|ids| !ids.is_empty())
        else {
            return Ok(Vec::new());
        };
        let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut documents = read_desired_state_documents_in_txn(
            txn,
            Collection::DatastoreToolSurface,
            &self.owner,
            &id_refs,
        )
        .await?;
        let mut names = Vec::new();
        for id in ids {
            let Some(value) = documents.remove(id.as_str()) else {
                continue;
            };
            let surface: gents_documents::DatastoreToolSurfaceDocument =
                serde_json::from_value(value)
                    .with_context(|| format!("decoding DatastoreToolSurface document {id}"))?;
            if !surface.enabled {
                continue;
            }
            for entry in surface.entries.as_deref().unwrap_or(&[]) {
                let name = entry.tool_name();
                if !names.iter().any(|existing| existing == name) {
                    names.push(name.to_owned());
                }
            }
        }
        Ok(names)
    }

    /// The `job` block of the first entry for this plugin in its pack's own
    /// Tools documents that carries one: what the pack's author reviewed.
    pub(crate) async fn reviewed_job(
        &self,
        txn: &ConfigApplyTxn<'_>,
    ) -> Result<Option<gents_protocol::job::PluginJobSettings>> {
        let coordinate = self.coordinate();
        let ids: Vec<&str> = self.tools_ids.iter().map(String::as_str).collect();
        let mut documents =
            read_desired_state_documents_in_txn(txn, Collection::Tools, &self.owner, &ids).await?;
        for id in &ids {
            let Some(value) = documents.remove(*id) else {
                continue;
            };
            let tools: Tools = serde_json::from_value(value)
                .with_context(|| format!("decoding the pack's Tools document {id}"))?;
            let job = tools
                .integrations
                .and_then(|integrations| integrations.plugins)
                .into_iter()
                .flatten()
                .find(|entry| entry.plugin == coordinate && entry.job.is_some())
                .and_then(|entry| entry.job);
            if job.is_some() {
                return Ok(job);
            }
        }
        Ok(None)
    }
}

/// Names in `report` the tools a wiring hid from direct calls or showed again.
fn report_presentation(report: &mut WireReport, before: &[String], after: &[String]) {
    let hidden: Vec<&str> = after
        .iter()
        .filter(|name| !before.contains(name))
        .map(String::as_str)
        .collect();
    if !hidden.is_empty() {
        report.changed.push(format!(
            "hid {} from direct calls: the model reaches them through script; remove them from hidden_tool_names to show them",
            hidden.join(", ")
        ));
    }
    let shown: Vec<&str> = before
        .iter()
        .filter(|name| !after.contains(name))
        .map(String::as_str)
        .collect();
    if !shown.is_empty() {
        report.changed.push(format!(
            "showed {} again: hiding needs script selected with tool_calls",
            shown.join(", ")
        ));
    }
}

/// Applies `plans` in order, each over the Tools and Context the ones before
/// it left, and writes every document they change once, in `txn`, as `write`
/// says. One report per plan.
pub async fn apply_batch(
    txn: &ConfigApplyTxn<'_>,
    plans: &[&PluginWiring],
    write: BatchWrite<'_>,
    profile_policy: &'static dyn gents_documents::inference_backend::AdvertisedProfilePolicy,
) -> Result<Vec<WireReport>> {
    let mut tools_by_id = BTreeMap::<(Option<String>, String), Tools>::new();
    let mut contexts_by_id = BTreeMap::<(Option<String>, String), AgentContext>::new();
    let mut reports = Vec::with_capacity(plans.len());
    for plan in plans {
        let agent_did = &plan.agent;
        let missing = |link: &str| format!("{link}. Next: {}", plan.next_step);
        let agent_tenant =
            read_desired_state_record_in_txn(txn, Collection::Agent, &plan.owner, agent_did)
                .await?
                .and_then(|(_, value)| {
                    value
                        .get("tenant_id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                });
        let (context, tools) = load_agent_context_and_tools_in_txn(txn, &plan.owner, agent_did)
            .await
            .with_context(|| missing(&format!("cannot read the Tools of {agent_did}")))?;
        let context =
            context.with_context(|| missing(&format!("{agent_did} has no Context document")))?;
        let tools =
            tools.with_context(|| missing(&format!("{agent_did} has no Tools document")))?;
        let context_key = (agent_tenant.clone(), context.context_id.clone());
        let tools_key = (agent_tenant, tools.tools_id.clone());
        let context = contexts_by_id.get(&context_key).cloned().unwrap_or(context);
        let tools = tools_by_id.get(&tools_key).cloned().unwrap_or(tools);
        let (tools, context, report) = plan.wired(txn, &tools, &context).await?;
        tools_by_id.insert(tools_key, tools);
        contexts_by_id.insert(context_key, context);
        reports.push(report);
    }
    if plans.is_empty() {
        return Ok(reports);
    }
    let document = |collection, value: Value| DesiredStateApplyDocument {
        collection,
        add: value.clone(),
        update: value,
    };
    let mut documents = match write {
        BatchWrite::Preview {
            installing: Some(config),
        } => {
            let mut config = config.clone();
            config
                .tools
                .retain(|tools| !tools_by_id.contains_key(&(None, tools.tools_id.clone())));
            config.contexts.retain(|context| {
                !contexts_by_id.contains_key(&(None, context.context_id.clone()))
            });
            DesiredStateApplyPlan::from_pack_config(&config)?
                .documents()
                .to_vec()
        }
        _ => Vec::with_capacity(tools_by_id.len() + contexts_by_id.len()),
    };
    for ((tenant_id, _), tools) in &tools_by_id {
        documents.push(document(
            Collection::Tools,
            stamp_tenant_metadata(serde_json::to_value(tools)?, tenant_id.as_deref()),
        ));
    }
    for ((tenant_id, _), context) in &contexts_by_id {
        documents.push(document(
            Collection::AgentContext,
            stamp_tenant_metadata(serde_json::to_value(context)?, tenant_id.as_deref()),
        ));
    }
    let desired = DesiredStateApplyPlan::new(documents)?;
    match write {
        BatchWrite::Apply => {
            apply_desired_state_plan(txn, &desired, profile_policy).await?;
        }
        BatchWrite::Preview { .. } => {
            validate_desired_state_plan(txn, &desired, profile_policy).await?;
        }
    }
    Ok(reports)
}
