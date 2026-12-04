use std::path::Path;

use gents_documents::operations::mcp_service as mcp_ops;
use gents_documents::operations::skill as skill_ops;
use gents_documents::patch::{SelfConfigPatch, SelfConfigTarget};
use gents_documents::skills::import::load_skill_source;
use gents_fs_runner::beneath::{Intent, Located};
use gents_inference::resolved::ProviderProfilePolicy;
use gents_protocol::operations::document::WriteMode;
use gents_protocol::operations::mcp_service::{McpRegisterInput, Toggle};
use gents_protocol::operations::StringUpdate;
use gents_store::config_client::ConfigAccess;
use serde_json::json;

use super::types::{DiscoveredEnvItem, EnvPayload, ImportApplyReport};

pub(crate) async fn apply_env_items(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: Option<&str>,
    items: &[DiscoveredEnvItem],
    report: &mut ImportApplyReport,
) {
    let policy = ProviderProfilePolicy;
    let existing_roots = load_existing_workspace_roots(access, node_did).await;
    let readers: Vec<String> = agent_did.map(str::to_owned).into_iter().collect();

    for item in items {
        match &item.payload {
            EnvPayload::Skill {
                skill_id,
                source_path,
                ..
            } => match import_one_skill(
                access,
                node_did,
                skill_id,
                source_path,
                item.source.as_str(),
                &policy,
            )
            .await
            {
                Ok(()) => report.skills_imported += 1,
                Err(error) => report.errors.push(format!("skill '{skill_id}': {error:#}")),
            },
            EnvPayload::WorkspaceRoot {
                root_path,
                display_name,
            } => {
                if existing_roots.contains(root_path.as_str()) {
                    continue;
                }
                match crate::surface::set_workspace_root_with_readers(
                    access,
                    node_did,
                    root_path,
                    display_name.as_deref(),
                    true,
                    &readers,
                )
                .await
                {
                    Ok(_) => report.workspace_roots_imported += 1,
                    Err(error) => report
                        .errors
                        .push(format!("workspace_root '{root_path}': {error:#}")),
                }
            }
            EnvPayload::McpService {
                service_id,
                endpoint,
                display_name,
                has_auth_headers,
            } => {
                if *has_auth_headers {
                    report.warnings.push(format!(
                        "mcp service '{service_id}' ({endpoint}) had inline headers that were omitted; configure auth in Gents separately"
                    ));
                }
                let input = McpRegisterInput {
                    service_id: service_id.clone(),
                    endpoint: endpoint.clone(),
                    display_name: match display_name {
                        Some(name) => StringUpdate::Set(name.clone()),
                        None => StringUpdate::Omitted,
                    },
                    description: StringUpdate::Set(format!(
                        "Imported from {}",
                        item.source.as_str()
                    )),
                    send_node_did: Toggle::Omitted,
                    enabled: Toggle::On,
                };
                match mcp_ops::register(access, node_did, &input, None, &policy, true).await {
                    Ok(_) => report.mcp_services_imported += 1,
                    Err(error) => report
                        .errors
                        .push(format!("mcp_service '{service_id}': {error:?}")),
                }
            }
            EnvPayload::AgentContext {
                context_id,
                display_name,
                description,
                system_prompt,
            } => {
                match save_agent_context(
                    access,
                    node_did,
                    context_id,
                    display_name,
                    description.as_deref(),
                    system_prompt,
                    item.source.as_str(),
                    &policy,
                )
                .await
                {
                    Ok(()) => report.agent_contexts_imported += 1,
                    Err(error) => report
                        .errors
                        .push(format!("agent_context '{context_id}': {error:#}")),
                }
            }
            EnvPayload::StdioMcpNotice { name, command } => {
                report.warnings.push(format!(
                    "skipped stdio MCP '{name}' (command '{command}'): core mcp-service supports HTTP/HTTPS endpoints only"
                ));
            }
        }
    }
}

async fn load_existing_workspace_roots(
    access: &ConfigAccess,
    node_did: &str,
) -> std::collections::BTreeSet<String> {
    use gents_protocol::document_query::{fields::workspace_root, Filter, Query, Selection};
    let rendered = Query::select(Selection::owned("root_path"))
        .filter(Filter::eq(workspace_root::NODE_DID, node_did))
        .render();
    let Ok(response) = access
        .transact_readonly("external_import.list_roots", |txn| {
            let rendered = rendered.clone();
            Box::pin(async move {
                txn.execute_with_variables(&rendered.document, &rendered.variables)
                    .await
            })
        })
        .await
    else {
        return std::collections::BTreeSet::new();
    };
    response
        .pointer("/data/WorkspaceRoot")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("root_path").and_then(serde_json::Value::as_str))
        .map(str::to_owned)
        .collect()
}

async fn import_one_skill(
    access: &ConfigAccess,
    node_did: &str,
    skill_id: &str,
    source_path: &Path,
    source: &str,
    policy: &ProviderProfilePolicy,
) -> anyhow::Result<()> {
    let mut document = load_skill_source(source_path, skill_id, node_did, |path| {
        Ok(Located::at(path, Intent::Existing)?)
    })?;
    for tag in ["imported".to_owned(), format!("source:{source}")] {
        if !document.tags.contains(&tag) {
            document.tags.push(tag);
        }
    }
    let patch = skill_ops::document_patch(&document)?;
    let write = skill_ops::SkillWrite {
        owner: node_did,
        skill_id,
        mode: WriteMode::Save,
        patch: &patch,
        node_binding: None,
    };
    skill_ops::save(access, &write, policy, true)
        .await
        .map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn save_agent_context(
    access: &ConfigAccess,
    node_did: &str,
    context_id: &str,
    display_name: &str,
    description: Option<&str>,
    system_prompt: &str,
    source: &str,
    policy: &ProviderProfilePolicy,
) -> anyhow::Result<()> {
    let mut patch: SelfConfigPatch = Vec::new();
    patch.push(("display_name".to_owned(), Some(json!(display_name))));
    if let Some(description) = description {
        patch.push(("description".to_owned(), Some(json!(description))));
    }
    patch.push(("system_prompt".to_owned(), Some(json!(system_prompt))));
    patch.push((
        "tags".to_owned(),
        Some(json!(["imported", format!("source:{source}")])),
    ));
    let write = gents_documents::operations::write::DocumentWrite {
        target: SelfConfigTarget::AgentContext,
        owner: node_did,
        id: context_id,
        mode: WriteMode::Save,
        patch: &patch,
        node_binding: None,
    };
    let write_ref = &write;
    access
        .transact_write("external_import.agent_context", |txn| {
            Box::pin(async move {
                let candidate =
                    gents_documents::operations::write::candidate_in_txn(txn, write_ref)
                        .await
                        .map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
                gents_documents::operations::write::publish_in_txn(
                    txn, write_ref, &candidate, policy, true,
                )
                .await
                .map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
                Ok::<(), anyhow::Error>(())
            })
        })
        .await
}
