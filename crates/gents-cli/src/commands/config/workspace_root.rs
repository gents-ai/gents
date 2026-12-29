use anyhow::{Context, Result};
use gents_protocol::operations::workspace_root::{
    EnabledUpdate, ReaderChange, WorkspaceRootError, WorkspaceRootPublish,
    WorkspaceRootReaderInput, WorkspaceRootVerb,
};
use gents_protocol::operations::StringUpdate;
use serde_json::json;

use crate::cli::output_format::OutputFormat;
use crate::cli::*;
use crate::commands::refusal::Refusal;
use crate::request_helpers::resolve_dual_id;
use crate::{print_json, resolve_config_access};

fn refused(verb: WorkspaceRootVerb) -> impl Fn(WorkspaceRootError) -> Refusal<WorkspaceRootError> {
    move |error| {
        let next = error.recovery(verb);
        Refusal::new(error, next)
    }
}

fn path_text(path: &std::path::Path) -> Result<&str> {
    path.to_str().with_context(|| {
        format!(
            "--path must be valid UTF-8 to be stored as a root_path, got {}",
            path.display()
        )
    })
}

pub(super) async fn workspace_root_list(args: ConfigListArgs) -> Result<()> {
    let (access, _) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let roots =
        gents_session::surface_root::root_publication::list_workspace_roots_with_readers(&access)
            .await
            .map_err(refused(WorkspaceRootVerb::Show))?;
    let rows = roots
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()?;
    match args.output.ensure_supported(
        "config workspace-root list",
        &[OutputFormat::Table, OutputFormat::Json],
    )? {
        OutputFormat::Json => {
            print_json(&json!({"collection":"WorkspaceRoot","count":rows.len(),"items":rows}))
        }
        OutputFormat::Table => {
            super::crud::print_workspace_root_readers_table(
                &roots
                    .iter()
                    .map(|listed| super::crud::WorkspaceRootReadership {
                        root_path: listed.root.root_path.clone(),
                        enabled: listed.root.enabled,
                        readers: match &listed.readers {
                            gents_protocol::operations::workspace_root::WorkspaceRootReaders::Known {
                                agents,
                            } => {
                                if agents.is_empty() {
                                    "(no reader: host tools cannot start)".to_owned()
                                } else {
                                    agents.join(", ")
                                }
                            }
                            gents_protocol::operations::workspace_root::WorkspaceRootReaders::Unknown {
                                reason,
                            } => format!("unknown ({reason})"),
                        },
                    })
                    .collect::<Vec<_>>(),
            );
            Ok(())
        }
        _ => unreachable!("validated output"),
    }
}

pub(super) async fn workspace_root_show(args: ConfigShowArgs) -> Result<()> {
    let id = resolve_dual_id(
        "workspace root",
        "--id",
        args.id.as_deref(),
        args.id_flag.as_deref(),
    )?;
    args.output
        .ensure_supported("config workspace-root show", &[OutputFormat::Json])?;
    let (access, _) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let root = gents_session::surface_root::root_publication::show_workspace_root_with_readers(
        &access, &id,
    )
    .await
    .map_err(refused(WorkspaceRootVerb::Show))?;
    print_json(&root)
}

pub(super) async fn workspace_root_set(args: WorkspaceRootUpsertArgs) -> Result<()> {
    let input = WorkspaceRootPublish {
        node_did: args.node_did,
        root_path: path_text(&args.path)?.to_owned(),
        display_name: args.display_name.map(StringUpdate::Set).unwrap_or_default(),
        enabled: match (args.enabled, args.disabled) {
            (true, _) => EnabledUpdate::Enable,
            (_, true) => EnabledUpdate::Disable,
            _ => EnabledUpdate::Omitted,
        },
        reader_agents: args.reader_agents,
    };
    let (access, _) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let receipt =
        gents_session::surface_root::root_publication::publish_workspace_root(&access, &input)
            .await
            .map_err(refused(WorkspaceRootVerb::Publish))?;
    print_json(&json!({
        "doc_id": receipt.doc_id,
        "root_path": receipt.root_path,
        "display_name": receipt.display_name,
        "enabled": receipt.enabled,
    }))
}

async fn change_reader(args: WorkspaceRootReaderArgs, change: ReaderChange) -> Result<()> {
    let verb = match change {
        ReaderChange::Grant => WorkspaceRootVerb::GrantReader,
        ReaderChange::Revoke => WorkspaceRootVerb::RevokeReader,
    };
    let (access, _) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let receipt = gents_session::surface_root::root_publication::change_workspace_root_reader(
        &access,
        &WorkspaceRootReaderInput {
            root_path: path_text(&args.path)?.to_owned(),
            agent_did: args.agent_did,
            change,
        },
    )
    .await
    .map_err(refused(verb))?;
    let agent = match change {
        ReaderChange::Grant => "granted_agent",
        ReaderChange::Revoke => "revoked_agent",
    };
    print_json(&json!({"root_path": receipt.root_path, agent: receipt.agent_did}))
}

pub(super) async fn workspace_root_grant_reader(args: WorkspaceRootReaderArgs) -> Result<()> {
    change_reader(args, ReaderChange::Grant).await
}

pub(super) async fn workspace_root_revoke_reader(args: WorkspaceRootReaderArgs) -> Result<()> {
    change_reader(args, ReaderChange::Revoke).await
}

async fn remove_target(
    access: &crate::config_writes::ConfigAccess,
    target: &str,
    explicit_path: bool,
) -> std::result::Result<
    gents_protocol::operations::workspace_root::WorkspaceRootRemoved,
    WorkspaceRootError,
> {
    if explicit_path || std::path::Path::new(target).is_absolute() {
        gents_session::surface_root::root_publication::remove_workspace_root(access, target).await
    } else {
        gents_session::surface_root::root_publication::remove_workspace_root_by_doc_id(
            access, target,
        )
        .await
    }
}

pub(super) async fn workspace_root_rm(args: WorkspaceRootRmArgs) -> Result<()> {
    let (target, explicit_path) = match args.path.as_deref() {
        Some(path) => (path_text(path)?.to_owned(), true),
        None => (
            resolve_dual_id(
                "workspace root",
                "--id",
                args.show.id.as_deref(),
                args.show.id_flag.as_deref(),
            )?,
            false,
        ),
    };
    args.show
        .output
        .ensure_supported("config workspace-root rm", &[OutputFormat::Json])?;
    let (access, _) =
        resolve_config_access(args.show.home.as_deref(), args.show.graphql.as_deref()).await?;
    let result = remove_target(&access, &target, explicit_path)
        .await
        .map_err(refused(WorkspaceRootVerb::Remove));
    crate::close_offline_access(access).await;
    let removed = result?;
    print_json(&json!({ "deleted": 1, "root_path": removed.root_path }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn workspace_root_rm_deletes_atomically_by_doc_id_or_path() -> Result<()> {
        let client = gents_host::test_support::ClientHome::new().await;
        let first_dir = tempfile::tempdir()?;
        let first_path = std::fs::canonicalize(first_dir.path())?;
        let first_str = first_path.to_str().context("utf8 temp path")?;
        let first = gents_session::surface_root::root_publication::publish_workspace_root(
            &client.access,
            &WorkspaceRootPublish {
                node_did: client.node_did().to_owned(),
                root_path: first_str.to_owned(),
                display_name: StringUpdate::Omitted,
                enabled: EnabledUpdate::Enable,
                reader_agents: Vec::new(),
            },
        )
        .await?;

        let removed_by_doc = remove_target(&client.access, &first.doc_id, false).await?;
        assert_eq!(removed_by_doc.doc_id, first.doc_id);
        assert_eq!(removed_by_doc.root_path, first.root_path);
        assert!(remove_target(&client.access, &first.doc_id, false)
            .await
            .is_err());

        let second_dir = tempfile::tempdir()?;
        let second_path = std::fs::canonicalize(second_dir.path())?;
        let second_str = second_path.to_str().context("utf8 temp path")?;
        let second = gents_session::surface_root::root_publication::publish_workspace_root(
            &client.access,
            &WorkspaceRootPublish {
                node_did: client.node_did().to_owned(),
                root_path: second_str.to_owned(),
                display_name: StringUpdate::Omitted,
                enabled: EnabledUpdate::Enable,
                reader_agents: Vec::new(),
            },
        )
        .await?;
        let removed_by_path = remove_target(&client.access, &second.root_path, true).await?;
        assert_eq!(removed_by_path.root_path, second.root_path);
        Ok(())
    }
}
