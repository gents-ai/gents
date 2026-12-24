//! `gents config pack ux`: inspect, lint, and preview DefraDB `Page` documents
//! on a node (`gents_client_ops::packs::ux_pages`, `gents_pack::plugin::ux::page`).

use anyhow::{Context as _, Result};

use crate::cli::args::{UxCommand, UxLintArgs, UxListArgs, UxModuleArgs, UxPreviewArgs};

pub(crate) async fn dispatch(command: UxCommand) -> Result<()> {
    match command {
        UxCommand::List(args) => list(args).await,
        UxCommand::Module(args) => module(args).await,
        UxCommand::Lint(args) => lint(args),
        UxCommand::Preview(args) => preview(args).await,
    }
}

async fn list(args: UxListArgs) -> Result<()> {
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let (access, home) = crate::resolve_config_access(Some(&home), None).await?;
    let node_did = gents_client_ops::packs::local_home_node_did(&home)?;
    let plugins = gents_client_ops::packs::ux_pages(access, node_did).await?;
    crate::print_json(&serde_json::json!({ "home": home, "plugins": plugins }))
}

async fn module(args: UxModuleArgs) -> Result<()> {
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let (access, home) = crate::resolve_config_access(Some(&home), None).await?;
    let node_did = gents_client_ops::packs::local_home_node_did(&home)?;
    let page = gents_documents::ux_page::find(&access, &node_did, &args.id).await?;
    crate::print_json(&serde_json::to_value(gents_documents::ux_page::module(
        &page,
    ))?)
}

async fn preview(args: UxPreviewArgs) -> Result<()> {
    use gents_tools::ux_preview as preview;
    use std::io::Write as _;

    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let (access, home) = crate::resolve_config_access(Some(&home), None).await?;
    let node_did = gents_client_ops::packs::local_home_node_did(&home)?;
    let target = preview::resolve_target(&access, &node_did, &args.target).await?;
    let rerun = format!(
        "gents config pack ux preview {} --home {} --out {}",
        args.target,
        home.display(),
        args.out.display()
    );
    let report = preview::run(
        preview::PreviewRequest {
            access,
            renderer: preview::Renderer::resolve(Some(&home), args.assets.as_deref())?,
            node_did,
            out: args.out,
            viewport: args.viewport,
        },
        target,
    )
    .await?;
    std::io::stdout()
        .write_all(report.to_text(&rerun).as_bytes())
        .context("writing the preview report")
}

fn lint(args: UxLintArgs) -> Result<()> {
    let findings = gents_pack::plugin::ux::lint_file(&gents_fs_runner::beneath::Located::at(
        &args.file,
        gents_fs_runner::beneath::Intent::Existing,
    )?)?;
    crate::print_json(&serde_json::json!({
        "file": args.file,
        "admitted": findings.is_empty(),
        "findings": findings,
    }))?;
    anyhow::ensure!(
        findings.is_empty(),
        "{} is refused by the static lint:\n{}",
        args.file.display(),
        gents_pack::plugin::ux::lint::describe(&findings)
    );
    Ok(())
}
