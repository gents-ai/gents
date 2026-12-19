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

pub(super) async fn workspace_root_rm(args: ConfigShowArgs) -> Result<()> {
    let root_path = resolve_dual_id(
        "workspace root",
        "--id",
        args.id.as_deref(),
        args.id_flag.as_deref(),
    )?;
    args.output
        .ensure_supported("config workspace-root rm", &[OutputFormat::Json])?;
    let (access, _) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref()).await?;
    let removed =
        gents_session::surface_root::root_publication::remove_workspace_root(&access, &root_path)
            .await
            .map_err(refused(WorkspaceRootVerb::Remove))?;
    print_json(&json!({ "deleted": 1, "root_path": removed.root_path }))
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::{Cli, Command, ConfigCommand, WorkspaceRootCommand};

    #[test]
    fn workspace_root_set_accepts_home_with_optional_graphql() {
        let cli = Cli::try_parse_from([
            "gents",
            "config",
            "workspace-root",
            "set",
            "--home",
            "/tmp/scratch-home",
            "--node-did",
            "did:key:z6MkTest",
            "--path",
            "/tmp/workspace",
        ])
        .expect("workspace-root set should parse --home without --graphql");

        let Some(Command::Config {
            command:
                ConfigCommand::WorkspaceRoot {
                    command: WorkspaceRootCommand::Set(args),
                },
        }) = cli.command
        else {
            panic!("expected Config::WorkspaceRoot::Set");
        };
        assert_eq!(
            args.home.as_deref(),
            Some(std::path::Path::new("/tmp/scratch-home"))
        );
        assert_eq!(args.graphql, None);
        assert_eq!(args.node_did, "did:key:z6MkTest");
        assert_eq!(args.path, std::path::Path::new("/tmp/workspace"));
    }

    #[test]
    fn workspace_root_set_accepts_home_and_explicit_graphql() {
        let cli = Cli::try_parse_from([
            "gents",
            "config",
            "workspace-root",
            "set",
            "--home",
            "/tmp/scratch-home",
            "--graphql",
            "http://127.0.0.1:9181/api/v0/graphql",
            "--node-did",
            "did:key:z6MkTest",
            "--path",
            "/tmp/workspace",
        ])
        .expect("workspace-root set should parse --home with --graphql");

        let Some(Command::Config {
            command:
                ConfigCommand::WorkspaceRoot {
                    command: WorkspaceRootCommand::Set(args),
                },
        }) = cli.command
        else {
            panic!("expected Config::WorkspaceRoot::Set");
        };
        assert_eq!(
            args.home.as_deref(),
            Some(std::path::Path::new("/tmp/scratch-home"))
        );
        assert_eq!(
            args.graphql.as_deref(),
            Some("http://127.0.0.1:9181/api/v0/graphql")
        );
    }
}
