use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use gents_loop::tool::{Tool, ToolCallEnvelope, ToolDefinition, ToolDyn};
use gents_protocol::tool_names::EXTERNAL_IMPORT_TOOL_NAME;
use gents_store::config_client::ConfigAccess;
use serde::Deserialize;
use serde_json::json;

use super::types::{to_value, ExternalImportError, ExternalSource, ImportOptions, ImportRoots};
use super::{apply_import, scan_and_preview, sync_status, ImportTarget};

const DESCRIPTION: &str = "Import conversation history from ~/.claude, ~/.codex, ~/.gemini/antigravity-cli, ~/.grok, and ~/.omp/agent into Gents sessions. Actions: help, scan, preview, apply, sync, status.";

const HELP: &str = r#"Import local conversation history from ~/.claude, ~/.codex, ~/.gemini/antigravity-cli, ~/.grok, and ~/.omp/agent.
Actions:
- scan / preview: discover sessions without writing; returns counts, skipped noise, warnings, and a plan digest.
- apply / sync: commit the previewed history plan; requires `digest` from preview.
- status: report stored ExternalImportCursor counts by source and status.
Options: sources (["claude","codex","agy","grok","omp"]), include_history, include_tmp, include_sidechains, include_empty, include_tool_outputs, archive_imported, share_with_archive_workers, force, project_filter, since, max_sessions.
share_with_archive_workers: Share newly created archived sessions with current and future archive workers of this Agent. They can read and update the whole session, including later turns if reopened. Off by default.
Environment config imports (workspace roots, MCP services, skills, agent contexts) require operator authority via `gents import apply`.
Secrets (.credentials.json, auth.json, google_accounts.json, keys) are unconditionally denied."#;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalImportParams {
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub sources: Option<Vec<String>>,
    #[serde(default)]
    pub include_env: Option<bool>,
    #[serde(default)]
    pub include_history: Option<bool>,
    #[serde(default)]
    pub include_tmp: Option<bool>,
    #[serde(default)]
    pub include_sidechains: Option<bool>,
    #[serde(default)]
    pub include_empty: Option<bool>,
    #[serde(default)]
    pub include_agents: Option<bool>,
    #[serde(default)]
    pub include_missing_roots: Option<bool>,
    #[serde(default)]
    pub include_tool_outputs: Option<bool>,
    #[serde(default)]
    pub archive_imported: Option<bool>,
    #[serde(default)]
    pub share_with_archive_workers: Option<bool>,
    #[serde(default)]
    pub force: Option<bool>,
    #[serde(default)]
    pub project_filter: Option<String>,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub max_sessions: Option<usize>,
    #[serde(default)]
    pub digest: Option<String>,
}

impl ExternalImportParams {
    fn to_options(&self) -> Result<ImportOptions, ExternalImportError> {
        if self.include_env == Some(true) {
            return Err(ExternalImportError::refused(
                "environment config import (workspace roots, MCP services, skills, agent contexts) requires operator authority via `gents import apply`",
            ));
        }
        let mut opts = ImportOptions {
            include_env: false,
            ..Default::default()
        };
        if let Some(sources) = &self.sources {
            if sources.is_empty() {
                return Err(ExternalImportError::refused(
                    "sources must not be empty when specified",
                ));
            }
            let mut parsed = Vec::with_capacity(sources.len());
            for source in sources {
                parsed.push(ExternalSource::parse(source)?);
            }
            opts.sources = parsed;
        }
        if let Some(v) = self.include_history {
            opts.include_history = v;
        }
        if let Some(v) = self.include_tmp {
            opts.include_tmp = v;
        }
        if let Some(v) = self.include_sidechains {
            opts.include_sidechains = v;
        }
        if let Some(v) = self.include_empty {
            opts.include_empty = v;
        }
        if let Some(v) = self.include_agents {
            opts.include_agents = v;
        }
        if let Some(v) = self.include_missing_roots {
            opts.include_missing_roots = v;
        }
        if let Some(v) = self.include_tool_outputs {
            opts.include_tool_outputs = v;
        }
        opts.share_with_archive_workers = self.share_with_archive_workers.unwrap_or_default();
        if let Some(v) = self.archive_imported {
            opts.archive_imported = v;
        }
        if let Some(v) = self.force {
            opts.force = v;
        }
        opts.project_filter = self.project_filter.clone();
        opts.since = self.since.clone();
        opts.max_sessions = self.max_sessions;
        Ok(opts)
    }
}

pub struct ExternalImportTool {
    access: ConfigAccess,
    node_did: String,
    agent_did: String,
    roots: ImportRoots,
}

impl ExternalImportTool {
    pub fn new(
        node: Arc<EmbeddedNode>,
        node_did: String,
        agent_did: String,
        agent_identity: &dyn gents_store::identity::NodeIdentity,
    ) -> anyhow::Result<Self> {
        let actor = identity::Did::new(&agent_did)?;
        let access = ConfigAccess::local_managed_agent(node, actor, agent_identity)?;
        Ok(Self {
            access,
            node_did,
            agent_did,
            roots: ImportRoots::from_user_home(),
        })
    }

    pub fn with_roots(mut self, roots: ImportRoots) -> Self {
        self.roots = roots;
        self
    }
}

pub fn external_import_tool(
    node: Arc<EmbeddedNode>,
    node_did: String,
    agent_did: String,
    agent_identity: &dyn gents_store::identity::NodeIdentity,
) -> anyhow::Result<Box<dyn ToolDyn>> {
    Ok(Box::new(ExternalImportTool::new(
        node,
        node_did,
        agent_did,
        agent_identity,
    )?))
}

fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: EXTERNAL_IMPORT_TOOL_NAME.to_owned(),
        description: DESCRIPTION.to_owned(),
        parameters: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["help", "scan", "preview", "apply", "sync", "status"]
                },
                "sources": {
                    "type": "array",
                    "items": { "type": "string", "enum": supported_source_names() }
                },
                "include_env": { "type": "boolean" },
                "include_history": { "type": "boolean" },
                "include_tmp": { "type": "boolean" },
                "include_sidechains": { "type": "boolean" },
                "include_empty": { "type": "boolean" },
                "include_agents": { "type": "boolean" },
                "include_missing_roots": { "type": "boolean" },
                "include_tool_outputs": { "type": "boolean" },
                "archive_imported": { "type": "boolean" },
                "share_with_archive_workers": {"type":"boolean", "description":"Share newly created archived sessions with current and future archive workers of this Agent. They can read and update the whole session, including later turns if reopened. Off by default."},
                "force": { "type": "boolean" },
                "project_filter": { "type": "string" },
                "since": { "type": "string" },
                "max_sessions": { "type": "integer", "minimum": 1 },
                "digest": { "type": "string" }
            }
        }),
    }
}

fn supported_source_names() -> Vec<&'static str> {
    super::registered_adapters()
        .iter()
        .map(|adapter| adapter.source().as_str())
        .collect()
}

impl Tool for ExternalImportTool {
    const NAME: &'static str = EXTERNAL_IMPORT_TOOL_NAME;

    type Error = ExternalImportError;
    type Args = ExternalImportParams;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        tool_definition()
    }

    async fn call(
        &self,
        args: Self::Args,
        context: &ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let action = args.action.as_deref().unwrap_or("preview");
        let runtime = context.runtime();
        let requester_did = runtime.as_ref().and_then(|rt| rt.requester_did.as_deref());

        let value = match action {
            "help" => json!({ "help": HELP }),
            "status" => to_value(&sync_status(&self.access, &self.node_did).await?)?,
            "scan" | "preview" => {
                let options = args.to_options()?;
                to_value(
                    &scan_and_preview(
                        &self.access,
                        &self.node_did,
                        &self.agent_did,
                        &self.roots,
                        &options,
                    )
                    .await?,
                )?
            }
            "apply" | "sync" => {
                let digest = args.digest.as_deref().filter(|d| !d.trim().is_empty()).ok_or_else(
                    || {
                        ExternalImportError::refused(
                            "apply/sync requires digest from preview; run {\"action\":\"preview\"} first",
                        )
                    },
                )?;
                let options = args.to_options()?;
                let target = ImportTarget {
                    node_did: &self.node_did,
                    agent_did: &self.agent_did,
                    requester_did,
                };
                to_value(
                    &apply_import(&self.access, &target, &self.roots, &options, Some(digest))
                        .await?,
                )?
            }
            other => {
                return Err(ExternalImportError::refused(format!(
                    "unknown external_import action '{other}'; call {{\"action\":\"help\"}}"
                )));
            }
        };

        serde_json::to_string(&value).map_err(|error| ExternalImportError::failed(&error.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::super::registered_adapters;
    use super::tool_definition;

    #[test]
    fn schema_sources_match_registered_adapters() {
        let schema = tool_definition().parameters;
        let offered = schema["properties"]["sources"]["items"]["enum"]
            .as_array()
            .expect("sources enum is an array")
            .iter()
            .map(|name| name.as_str().expect("source name is a string"))
            .collect::<Vec<_>>();
        let registered = registered_adapters()
            .iter()
            .map(|adapter| adapter.source().as_str())
            .collect::<Vec<_>>();
        assert_eq!(offered, registered);
        assert!(offered.contains(&"grok"));
    }
}
