use std::collections::{BTreeMap, BTreeSet};

use gents_protocol::job::DynamicMode;

use crate::pack::{InstalledVia, PackMetadata};
use gents_documents::{PackConfig, Tools};

/// Lean `packJobBlockAdmissible`: a pack-shipped job block installs only on an
/// install that records `Operator` (`installer_provenance`), with targets and trusted packs drawn from the pack and its
/// dependencies, and dynamic scripts off or check.
pub fn job_block_admissible(
    via: InstalledVia,
    closure: &[String],
    targets_from: &[String],
    trusted: &[String],
    dynamic: DynamicMode,
) -> bool {
    via == InstalledVia::Operator
        && targets_from
            .iter()
            .chain(trusted)
            .all(|coordinate| closure.contains(coordinate))
        && matches!(dynamic, DynamicMode::Off | DynamicMode::Check)
}

/// Decides every job block of a pack's Tools document through
/// [`job_block_admissible`]. `shipped` lists the pack and each resolved
/// dependency with the configuration it ships, so a target id is traced to the
/// coordinate that ships it.
pub fn pack_job_block_admissible(
    tools_doc: &Tools,
    pack: &PackMetadata,
    coordinate: &str,
    shipped: &[(String, &PackConfig)],
    installed_via: InstalledVia,
) -> anyhow::Result<()> {
    let closure: Vec<String> = std::iter::once(coordinate.to_owned())
        .chain(dependency_coordinates(pack))
        .chain(shipped.iter().map(|(shipper, _)| shipper.clone()))
        .collect();
    let plugins = tools_doc
        .integrations
        .iter()
        .flat_map(|integrations| integrations.plugins.iter().flatten());
    for plugin in plugins {
        let Some(job) = &plugin.job else { continue };
        let targets_from: Vec<String> = job
            .agent_targets
            .iter()
            .map(|id| {
                shipped
                    .iter()
                    .find(|(_, config)| config.agent_targets.iter().any(|t| &t.target_id == id))
                    .map_or_else(
                        || format!("<no pack ships {id}>"),
                        |(shipper, _)| shipper.clone(),
                    )
            })
            .collect();
        anyhow::ensure!(
            job_block_admissible(
                installed_via,
                &closure,
                &targets_from,
                &job.policy.trusted_packs,
                job.policy.dynamic,
            ),
            "plugin {:?} ships a job block this install cannot grant. A pack-shipped job \
             block needs an operator install or an agent install under pack authority \
             (self_config.enable_pack_authority), job.agent_targets that name AgentTargets shipped \
             by {coordinate} or its dependencies, job.policy.trusted_packs within {coordinate} \
             and its dependencies, and job.policy.dynamic off or check; a pack never ships run, which is set on the selecting \
             Tools after install. Next: an agent that holds pack authority repeats this install \
             (config [\"tools\",\"get\"] shows self_config.enable_pack_authority); without it, the node's User \
             installs the pack with `gents config pack install`, or you drop the job block from \
             the pack and install the rest",
            plugin.plugin
        );
    }
    Ok(())
}

/// A pack's dependencies as full coordinates: a bare name is in the default
/// namespace, as the resolver reads it.
fn dependency_coordinates(pack: &PackMetadata) -> impl Iterator<Item = String> + '_ {
    pack.dependencies.iter().map(|dependency| {
        let (namespace, name) = crate::pack::registry::split_pack_coordinate(dependency);
        format!("{namespace}/{name}")
    })
}

/// Decides the job blocks of every pack of an install graph, each against the
/// packs its own dependencies reach.
pub fn graph_job_blocks_admissible(
    graph: &[(&str, &PackMetadata, &PackConfig)],
    installed_via: InstalledVia,
) -> anyhow::Result<()> {
    let dependencies: BTreeMap<&str, Vec<String>> = graph
        .iter()
        .map(|(coordinate, pack, _)| (*coordinate, dependency_coordinates(pack).collect()))
        .collect();
    for (coordinate, pack, config) in graph {
        let mut reachable = BTreeSet::new();
        let mut stack = vec![*coordinate];
        while let Some(next) = stack.pop() {
            if reachable.insert(next) {
                stack.extend(
                    dependencies
                        .get(next)
                        .into_iter()
                        .flatten()
                        .map(String::as_str),
                );
            }
        }
        let shipped: Vec<(String, &PackConfig)> = graph
            .iter()
            .filter(|(shipper, _, _)| reachable.contains(shipper))
            .map(|(shipper, _, config)| ((*shipper).to_owned(), *config))
            .collect();
        for tools in &config.tools {
            pack_job_block_admissible(tools, pack, coordinate, &shipped, installed_via)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn job_block_admissible_matches_lean() {
        gents_lean_vocab::families::plugin_job_pack_block_admission::replay::<
            DynamicMode,
            InstalledVia,
        >(|i| {
            gents_lean_vocab::families::plugin_job_pack_block_admission::PackBlockOutput {
                admissible: job_block_admissible(
                    i.via,
                    &i.closure,
                    &i.block.targets_from,
                    &i.block.trusted,
                    i.block.dynamic,
                ),
            }
        });
    }
}
