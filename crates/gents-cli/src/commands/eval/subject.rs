//! CLI adapter over `gents_eval::subject`.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::json;

use crate::cli::{CommandExecutionArg, EvalSubjectArgs};
use gents_eval::runner::divergence::{build_divergence, definition_divergences};
pub(crate) use gents_eval::subject::{
    asset_files, layers_on_engineer, pack_divergences, read_pack_dir, suite_fixtures,
    SubjectCommandExecution, SubjectFiles, SubjectProvenance, MANIFEST,
};
#[cfg(test)]
use gents_eval::subject::{CONFIG, PROVENANCE};
use gents_eval::verify_suites::suite_file::ENGINEER_SLOT as SLOT;
#[cfg(test)]
use gents_eval::verify_suites::suite_file::{ENGINEER_CONTEXT_ID as CONTEXT_ID, SUITE_FILE};

fn to_command_execution(arg: CommandExecutionArg) -> SubjectCommandExecution {
    match arg {
        CommandExecutionArg::Off => SubjectCommandExecution::Off,
        CommandExecutionArg::Unrestricted => SubjectCommandExecution::Unrestricted,
    }
}

pub(crate) fn engineer_subject(command_execution: CommandExecutionArg) -> Result<SubjectFiles> {
    gents_eval::subject::engineer_subject(to_command_execution(command_execution))
}

pub(super) fn write(args: &EvalSubjectArgs, out: &mut dyn Write) -> Result<()> {
    anyhow::ensure!(
        !args.out.exists(),
        "{} already exists; the subject is written into a new directory",
        args.out.display()
    );
    let base = match &args.from {
        Some(dir) => read_pack_dir(dir)?,
        None => engineer_subject(CommandExecutionArg::Unrestricted)?,
    };
    let provenance = SubjectProvenance {
        from: args.from.as_ref().map(|dir| dir.display().to_string()),
        command_execution: to_command_execution(args.command_execution),
        fixtures: match &args.suite {
            Some(dir) => suite_fixtures(dir)?,
            None => Vec::new(),
        },
    };
    let suite = args.suite.clone().unwrap_or_default();
    let files =
        gents_eval::subject::layered(base, &provenance, &|asset| asset_files(&suite, asset))?;
    let mut divergences = gents_eval::subject::subject_divergences(&files);
    if let Some(dir) = &args.suite {
        divergences.extend(definition_divergences(&suite_definition(dir)?));
    }
    divergences.extend(build_divergence(
        &super::source_commit(),
        super::source_dirty(),
    ));
    gents_eval::subject::write_subject_files(&args.out, &files)?;
    super::write_json(
        out,
        &json!({
            "subject": args.out,
            "from": args.from.as_ref().map_or_else(|| json!("gents init --engineer"), |dir| json!(dir)),
            "agent_slot": SLOT,
            "command_execution": args.command_execution,
            "fixtures": provenance.fixtures.iter().map(|fixture| &fixture.name).collect::<Vec<_>>(),
            "files": files.keys().collect::<Vec<_>>(),
            "divergences": divergences,
        }),
    )
}

fn suite_definition(dir: &Path) -> Result<gents_documents::EvalDefinition> {
    let manifest: gents_pack::pack::PackManifest = serde_json::from_slice(
        &std::fs::read(dir.join(MANIFEST))
            .with_context(|| format!("reading {}/{MANIFEST}", dir.display()))?,
    )?;
    let config = gents_pack::pack::load_pack_config(
        &manifest,
        &gents_pack::pack::PackInstallOptions {
            node_did: "did:key:suite".into(),
        },
        &|path| Ok(std::fs::read(dir.join(path))?),
        &|_| None,
    )?;
    config
        .eval_definitions
        .into_iter()
        .next()
        .with_context(|| format!("{} carries no eval definition", dir.display()))
}

#[cfg(test)]
mod tests;
