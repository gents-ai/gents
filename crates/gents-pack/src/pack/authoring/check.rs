use std::path::PathBuf;

use anyhow::{Context, Result};
use gents_fs_runner::beneath::{ChildKind, OpenRoot, RootDir, Walk};
use serde::Serialize;

use crate::pack::archive::{pack_built_dir, PackArchive};
use crate::pack::{declared_paths, PackManifest};

pub const PLACEHOLDER_OWNER: &str = "did:key:zPackCheckPlaceholderOwner";

#[derive(Debug, Serialize)]
pub struct CheckReport {
    pub dir: PathBuf,
    pub pack: Option<String>,
    pub digest: Option<String>,
    pub problems: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub undeclared: Vec<String>,
    pub unverified: Vec<&'static str>,
    /// Plugins whose source has no built artifact yet, and page modules that
    /// are not the build of their sources.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unbuilt: Vec<String>,
}

pub async fn check_dir(dir: impl OpenRoot) -> CheckReport {
    let mut report = CheckReport {
        dir: PathBuf::new(),
        pack: None,
        digest: None,
        problems: Vec::new(),
        undeclared: Vec::new(),
        unverified: Vec::new(),
        unbuilt: Vec::new(),
    };
    let dir = match dir
        .open_root()
        .context("opening the pack directory that holds manifest.json")
    {
        Ok(dir) => dir,
        Err(error) => {
            report.problems.push(format!("{error:#}"));
            return report;
        }
    };
    report.dir = dir.path().to_path_buf();
    nuclei::task::spawn_blocking(move || check_opened(&dir, report)).await
}

/// Reads, compiles and packs the whole directory: work for a blocking thread.
fn check_opened(dir: &RootDir, mut report: CheckReport) -> CheckReport {
    let manifest = match read_manifest(dir) {
        Ok(manifest) => manifest,
        Err(error) => {
            report.problems.push(format!("{error:#}"));
            return report;
        }
    };
    report.pack = Some(manifest.name.clone());
    let mut unbuilt = check_files(dir, &manifest, &mut report.problems, &mut report.undeclared);
    if !report.problems.is_empty() {
        return report;
    }
    // Before the unbuilt early return: a scaffolded pack is linted on its
    // first `check`, not only once its .afb plugins have been built.
    let unbuilt_pages = check_pack_pages(dir, &manifest, &mut report.problems);
    if !unbuilt.is_empty() || !unbuilt_pages.is_empty() {
        if let Err(error) = crate::pack::validate_manifest(&manifest.name, &manifest) {
            report.problems.push(format!("{error:#}"));
        }
        if !unbuilt.is_empty() && manifest.has_documents() {
            report.problems.push(format!(
                "build the plugins ({}) with pack build before checking its configuration",
                unbuilt.join(", ")
            ));
        }
        if manifest
            .metadata
            .assets
            .iter()
            .any(|asset| asset == "README.md")
        {
            check_readme(dir, &mut report.problems);
        }
        unbuilt.extend(unbuilt_pages);
        report.unbuilt = unbuilt;
        return report;
    }

    let archive = match pack_built_dir(dir, &crate::pack::core_packs::runtime_release())
        .and_then(|(bytes, _)| PackArchive::from_bytes(&bytes).map_err(anyhow::Error::from))
    {
        Ok(archive) => archive,
        Err(error) => {
            report
                .problems
                .push(gents_protocol::error_chain::ErrorChain(error.as_ref()).to_string());
            return report;
        }
    };
    report.digest = Some(archive.digest().to_owned());

    if manifest.has_documents() {
        match load_config(&archive) {
            Ok(config) => {
                check_non_portable_plugin_pins(&config.documents, &manifest, &mut report.problems);
                if config
                    .documents
                    .event_sources
                    .iter()
                    .any(|source| source.filter.is_some())
                {
                    report.unverified.push("event_source_filters");
                }
            }
            Err(error) => report.problems.push(format!("{error:#}")),
        }
    }
    if archive.asset("experiment.json").is_ok() {
        report.unverified.push("experiment_scenario");
    }
    check_readme(dir, &mut report.problems);
    report
}

pub fn read_manifest(dir: impl OpenRoot) -> Result<PackManifest> {
    let dir = dir.open_root()?;
    let path = dir.path().join("manifest.json");
    let mut file = crate::pack::open_pack_asset(&dir, "manifest.json")
        .with_context(|| format!("reading {}", path.display()))?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

pub fn check_files(
    dir: &RootDir,
    manifest: &PackManifest,
    problems: &mut Vec<String>,
    undeclared: &mut Vec<String>,
) -> Vec<String> {
    check_declared_schema_assets(manifest, problems);
    let declared = declared_paths(manifest);
    let mut unbuilt = Vec::new();
    for path in &declared {
        if dir.is_file(path) {
            continue;
        }
        match manifest
            .metadata
            .plugins
            .iter()
            .find(|plugin| &plugin.artifact == path && plugin.source.is_some())
        {
            Some(plugin) => unbuilt.push(plugin.name.clone()),
            // `check_pack_pages` reports a page module the build has yet to write.
            None => match super::pages::source_entry(dir, path) {
                Ok(Some(_)) => {}
                Ok(None) => problems.push(format!("declares {path}, which is missing")),
                Err(error) => problems.push(format!("{:#}", anyhow::Error::from(error))),
            },
        }
    }
    let sources: Vec<String> = manifest
        .metadata
        .plugins
        .iter()
        .filter_map(|plugin| plugin.source.as_ref())
        .map(|source| format!("{}/", source.trim_end_matches('/')))
        .collect();
    let mut present = Vec::new();
    if let Err(error) = present_files(dir, &mut present) {
        problems.push(format!("{error:#}"));
    }
    let page_dirs = super::pages::compiled_page_dirs(dir, &declared).unwrap_or_else(|error| {
        problems.push(format!("{:#}", anyhow::Error::from(error)));
        Vec::new()
    });
    for path in present {
        if declared.binary_search(&path).is_err()
            && !sources
                .iter()
                .any(|source| path.starts_with(source.as_str()))
            && !super::pages::is_page_source(&page_dirs, &path)
        {
            undeclared.push(path);
        }
    }
    undeclared.sort();
    unbuilt
}

/// Every SDL file under `schemas/` declared in `manifest.assets` of a document
/// pack (`manifest.config.is_some()`) must also be listed in `manifest.schemas`
/// so manifest validation, `pack check`, and eval harnesses recognize it.
/// Plugin-only packs (`manifest.config.is_none()`) cannot declare
/// `manifest.schemas` (enforced by `manifest_validation`) and are skipped.
pub(super) fn check_declared_schema_assets(manifest: &PackManifest, problems: &mut Vec<String>) {
    if manifest.config.is_none() {
        return;
    }
    for path in &manifest.metadata.assets {
        let lower = path.to_ascii_lowercase();
        if path.starts_with("schemas/")
            && (lower.ends_with(".graphql") || lower.ends_with(".gql"))
            && !manifest.schemas.contains(path)
        {
            problems.push(format!(
                "schema asset {path} is listed in manifest.assets but missing from manifest.schemas; add it to manifest.schemas"
            ));
        }
    }
}

pub(super) fn ensure_declared_schema_assets(manifest: &PackManifest) -> Result<()> {
    let mut problems = Vec::new();
    check_declared_schema_assets(manifest, &mut problems);
    anyhow::ensure!(
        problems.is_empty(),
        "manifest.schemas is missing declared schema assets:\n{}",
        problems.join("\n")
    );
    Ok(())
}

fn present_files(dir: &RootDir, out: &mut Vec<String>) -> Result<()> {
    dir.walk(|entry| {
        let name = entry.name().to_string_lossy();
        if name.starts_with('.')
            || matches!(
                name.as_ref(),
                "runs" | "target" | "node_modules" | "__pycache__"
            )
        {
            return Ok(Walk::Skip);
        }
        if entry.kind() != ChildKind::Directory {
            out.push(entry.relative().to_string_lossy().into_owned());
        }
        Ok(Walk::Enter)
    })
    .with_context(|| format!("reading {}", dir.path().display()))
}

pub fn load_config(archive: &PackArchive) -> Result<crate::pack::AuthoredPackConfig> {
    let config = crate::pack::load_pack_authoring_config(
        archive.manifest(),
        &crate::pack::PackInstallOptions {
            node_did: PLACEHOLDER_OWNER.into(),
        },
        &|path| archive.asset(path).map(Vec::from),
        &|_| None,
    )?;
    gents_documents::DesiredStateApplyPlan::from_pack_config(&config.documents)?;
    check_surface_entries(&config.documents)?;
    Ok(config)
}

fn check_surface_entries(config: &gents_documents::PackConfig) -> Result<()> {
    for surface in &config.datastore_tool_surfaces {
        for entry in surface.entries.as_deref().unwrap_or(&[]) {
            entry.validate().with_context(|| {
                format!(
                    "datastore surface {} tool {}",
                    surface.surface_id,
                    entry.tool_name()
                )
            })?;
        }
    }
    Ok(())
}

pub fn check_readme(dir: &RootDir, problems: &mut Vec<String>) {
    match read_pack_text_asset(dir, "README.md") {
        Ok(text) if text.contains("## ") => {}
        Ok(_) => problems.push("README.md needs sections on configuration and usage".into()),
        Err(_) => problems.push("README.md is missing".into()),
    }
}

fn read_pack_text_asset(dir: &RootDir, path: &str) -> Result<String> {
    let mut file = crate::pack::open_pack_asset(dir, path)?;
    let mut text = String::new();
    std::io::Read::read_to_string(&mut file, &mut text)
        .with_context(|| format!("reading {path}"))?;
    Ok(text)
}

/// The pages of a pack directory, linted, and the page modules among them
/// that are compiled from sources.
#[derive(Debug, Default)]
pub(super) struct PackPages {
    /// Each page's id and its lint findings.
    pub linted: Vec<(String, Vec<crate::plugin::ux::lint::Finding>)>,
    pub built: Vec<super::pages::BuiltPage>,
}

/// Validates and lints every `Page` of `manifest.config` in `dir` as an
/// install decodes it: variables substituted, `./` sidecars read, owner bound.
/// A page module with sources beside it is the build of those sources,
/// whatever the directory holds for it yet.
pub(super) fn lint_pack_pages(dir: &RootDir, manifest: &PackManifest) -> Result<PackPages> {
    let Some(config_path) = manifest.config.as_deref() else {
        return Ok(PackPages::default());
    };
    let text = read_pack_text_asset(dir, config_path)?;
    let mut value: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {config_path}"))?;
    let Some(pages) = value.get_mut("pages").map(serde_json::Value::take) else {
        return Ok(PackPages::default());
    };
    let read_asset = |path: &str| read_pack_text_asset(dir, path).map(String::into_bytes);
    let built = std::cell::RefCell::new(Vec::new());
    let config = crate::pack::decode_pack_config(
        serde_json::json!({ "pages": pages }),
        Some(&crate::pack::PackInstallOptions {
            node_did: PLACEHOLDER_OWNER.into(),
        }),
        &|_| None,
        &|collection, _, reference| {
            let compiled = match collection {
                gents_store::collection::Collection::Page => {
                    crate::pack::loader::sidecar_path(reference, config_path, manifest)?
                        .map(|path| super::pages::build_page(dir, &path))
                        .transpose()?
                        .flatten()
                }
                _ => None,
            };
            if let Some(page) = compiled {
                let module = page.module.clone();
                built.borrow_mut().push(page);
                return Ok(module);
            }
            let mut source = reference.to_owned();
            crate::pack::loader::hydrate_sidecar(&mut source, config_path, manifest, &read_asset)?;
            Ok(source)
        },
    )?;
    let linted = config
        .pages
        .iter()
        .map(|page| {
            page.validate()?;
            Ok((page.page_id.clone(), crate::plugin::ux::page::lint(page)))
        })
        .collect::<Result<_>>()?;
    Ok(PackPages {
        linted,
        built: built.into_inner(),
    })
}

/// The static lint every `Page` document in `pack_config.json` must pass.
/// Returns the page modules the directory does not hold as their sources
/// build them.
fn check_pack_pages(
    dir: &RootDir,
    manifest: &PackManifest,
    problems: &mut Vec<String>,
) -> Vec<String> {
    let pages = match lint_pack_pages(dir, manifest) {
        Ok(pages) => pages,
        Err(error) => {
            problems.push(format!("{error:#}"));
            return Vec::new();
        }
    };
    for (name, findings) in pages.linted {
        if !findings.is_empty() {
            problems.push(format!(
                "page {name:?} is refused by the static lint:\n{}",
                crate::plugin::ux::lint::describe(&findings)
            ));
        }
    }
    let mut unbuilt = Vec::new();
    for page in pages.built {
        let current = dir
            .read(&page.output)
            .is_ok_and(|held| held == page.module.as_bytes());
        if !current {
            problems.push(format!(
                "the page module {} is not the build of {}; run pack build",
                page.output, page.entry
            ));
            unbuilt.push(page.output);
        }
    }
    unbuilt
}

/// Rejects `node/*` plugin coordinates in `pack_config.json` `tools[].integrations.plugins`:
/// a source-built `node/NAME` plugin exists only on the authoring node and is not portable.
fn check_non_portable_plugin_pins(
    config: &gents_documents::PackConfig,
    manifest: &PackManifest,
    problems: &mut Vec<String>,
) {
    let prefix = format!(
        "{}/",
        gents_documents::source_workspace::PLUGIN_SOURCE_NAMESPACE
    );
    for tools in &config.tools {
        for plugin in tools
            .integrations
            .as_ref()
            .and_then(|integrations| integrations.plugins.as_deref())
            .unwrap_or_default()
        {
            if let Some(name) = plugin.plugin.strip_prefix(&prefix) {
                problems.push(format!(
                    "tools {:?} selects non-portable plugin {:?}; bundle it via pack export --source {name} or manifest.json plugins and select {}/{name}",
                    tools.tools_id, plugin.plugin, manifest.metadata.namespace
                ));
            }
        }
    }
}

/// Names each event Trigger whose Task's agent can write that Trigger's source
/// collection, directly or through a datastore write tool: every such write
/// fires the Task again. A filter may exclude those writes, so this warns.
pub fn self_write_warnings(config: &gents_documents::PackConfig) -> Vec<String> {
    use gents_documents::TriggerSource;
    let mut warnings = Vec::new();
    for trigger in &config.triggers {
        let TriggerSource::Event { event_source_id } = &trigger.source else {
            continue;
        };
        let Some(source) = config
            .event_sources
            .iter()
            .find(|source| &source.event_source_id == event_source_id)
        else {
            continue;
        };
        let Some(task) = config
            .tasks
            .iter()
            .find(|task| task.task_id == trigger.task_id)
        else {
            continue;
        };
        let Some(tools) = config
            .agents
            .iter()
            .find(|agent| agent.agent_did == task.agent_did)
            .and_then(|agent| agent.context_id.as_ref())
            .and_then(|id| {
                config
                    .contexts
                    .iter()
                    .find(|context| &context.context_id == id)
            })
            .and_then(|context| context.tools_id.as_ref())
            .and_then(|id| config.tools.iter().find(|tools| &tools.tools_id == id))
        else {
            continue;
        };
        let direct = tools
            .datastore
            .as_ref()
            .and_then(|datastore| datastore.write_collections.as_deref())
            .unwrap_or(&[])
            .iter()
            .any(|collection| collection == &source.source_collection);
        let surfaced = gents_documents::merge_datastore_tool_surfaces(
            tools,
            config.datastore_tool_surfaces.iter(),
        )
        .is_ok_and(|merged| {
            merged
                .write_tools
                .iter()
                .any(|tool| tool.collection == source.source_collection)
                || merged
                    .update_tools
                    .iter()
                    .any(|tool| tool.collection == source.source_collection)
        });
        if direct || surfaced {
            warnings.push(format!(
                "trigger {}: agent {} of task {} can write {}, the collection this trigger watches, so each such write fires the task again; filter the event source to exclude them, or confirm the loop is intended (max_fires_per_hour bounds a runaway)",
                trigger.trigger_id, task.agent_did, task.task_id, source.source_collection
            ));
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn self_writing_config(write_collections: &[&str]) -> gents_documents::PackConfig {
        serde_json::from_value(serde_json::json!({
            "agents": [{"agent_did": "did:key:zWriter", "creation_nonce": "n", "node_did": PLACEHOLDER_OWNER, "context_id": "ctx", "inference_profile_id": "p"}],
            "contexts": [{"context_id": "ctx", "node_did": PLACEHOLDER_OWNER, "tools_id": "t"}],
            "tools": [{"tools_id": "t", "node_did": PLACEHOLDER_OWNER,
                "datastore": {"write_collections": write_collections}}],
            "tasks": [{"task_id": "turn", "node_did": PLACEHOLDER_OWNER, "agent_did": "did:key:zWriter", "prompt_template": "go"}],
            "event_sources": [{"event_source_id": "moves", "node_did": PLACEHOLDER_OWNER, "source_collection": "Move"}],
            "triggers": [{"trigger_id": "on-move", "node_did": PLACEHOLDER_OWNER, "task_id": "turn",
                "source": {"kind": "event", "event_source_id": "moves"}}],
        }))
        .unwrap()
    }

    #[test]
    fn self_writing_trigger_is_warned_and_an_unrelated_write_grant_is_not() {
        let warnings = self_write_warnings(&self_writing_config(&["Move"]));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("on-move") && warnings[0].contains("Move"));
        assert!(self_write_warnings(&self_writing_config(&["Scoreboard"])).is_empty());
    }

    #[test]
    fn upsert_key_fields_follow_the_declaration_model() {
        for case in gents_lean_vocab::families::datastore_upsert_declaration::cases() {
            let mut config = serde_json::to_value(self_writing_config(&[])).unwrap();
            config["datastore_tool_surfaces"] = serde_json::json!([{
                "surface_id": "settings",
                "node_did": PLACEHOLDER_OWNER,
                "entries": [{
                    "kind": "upsert",
                    "tool_name": "save_settings",
                    "collection": "Settings",
                    "fields": case.input.fields.iter()
                        .map(|name| serde_json::json!({"name": name}))
                        .collect::<Vec<_>>(),
                    "key_fields": case.input.keys,
                }],
            }]);
            let config: gents_documents::PackConfig = serde_json::from_value(config).unwrap();
            case.check(check_surface_entries(&config).is_ok());
        }
    }

    fn scaffold_minimal(dir: &std::path::Path, name: &str) {
        super::super::scaffold::scaffold(
            dir,
            name,
            &super::super::scaffold::ScaffoldInput {
                namespace: "acme".into(),
                template: Some(super::super::template::Template::Minimal),
                language: None,
                ux: false,
            },
        )
        .unwrap();
    }

    fn scaffold_page_pack(dir: &std::path::Path) {
        super::super::scaffold::scaffold(
            dir,
            "review_toolkit",
            &super::super::scaffold::ScaffoldInput {
                namespace: "acme".into(),
                template: Some(super::super::template::Template::Assets),
                language: None,
                ux: true,
            },
        )
        .unwrap();
    }

    fn build(dir: &std::path::Path) -> Result<super::super::build::BuildReport> {
        super::super::build::build_pack(dir, &crate::test_support::NoPlugins, None)
    }

    #[nuclei::test]
    async fn a_page_sidecar_path_takes_its_variable_default() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_page_pack(&dir);
        let path = dir.join("pack_config.json");
        let mut config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        config["pages"][0]["module"] =
            serde_json::json!("./pages/review_toolkit/${PAGE_MODULE:-page.js}");
        std::fs::write(&path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();

        let report = check_dir(&dir).await;
        assert!(report.problems.is_empty(), "{:#?}", report.problems);
        assert_eq!(build(&dir).unwrap().pages, ["review_toolkit"]);
    }

    #[nuclei::test]
    async fn check_and_build_refuse_a_page_an_install_would_refuse() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_page_pack(&dir);
        let entry = dir.join("pages/review_toolkit/page.js");
        let mut module = std::fs::read_to_string(&entry).unwrap();
        module.push_str(&format!(
            "/*{}*/\n",
            "x".repeat(gents_documents::MAX_PAGE_SOURCE_BYTES)
        ));
        std::fs::write(&entry, module).unwrap();

        let report = check_dir(&dir).await;
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("stores at most")),
            "{:#?}",
            report.problems
        );
        let refused = build(&dir).unwrap_err();
        assert!(
            format!("{refused:#}").contains("stores at most"),
            "{refused:#}"
        );
    }

    #[nuclei::test]
    async fn a_scaffolded_minimal_pack_checks_clean_with_a_digest() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_minimal(&dir, "review_toolkit");
        let report = check_dir(&dir).await;
        assert!(report.problems.is_empty(), "{:#?}", report.problems);
        assert!(report.unverified.is_empty(), "{:#?}", report.unverified);
        assert!(report.digest.is_some());
    }

    #[cfg(unix)]
    #[nuclei::test]
    async fn native_check_and_pack_writer_refuse_manifest_symlinks_outside_the_pack() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_minimal(&dir, "review_toolkit");
        let manifest = std::fs::read(dir.join("manifest.json")).unwrap();
        let sentinel = outside.path().join("manifest.json");
        std::fs::write(&sentinel, manifest).unwrap();
        std::fs::remove_file(dir.join("manifest.json")).unwrap();
        std::os::unix::fs::symlink(&sentinel, dir.join("manifest.json")).unwrap();

        let report = check_dir(&dir).await;
        assert!(report.pack.is_none(), "native check must reject the link");
        assert!(!report.problems.is_empty());
        assert!(
            crate::pack::archive::pack_dir(&dir).is_err(),
            "pack writer must reject the same external manifest link"
        );
    }

    #[nuclei::test]
    async fn missing_and_undeclared_files_are_each_named() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_minimal(&dir, "review_toolkit");
        let manifest = read_manifest(&dir).unwrap();
        let dropped = manifest.metadata.assets[0].clone();
        std::fs::remove_file(dir.join(&dropped)).unwrap();
        std::fs::write(dir.join("notes.md"), "stray").unwrap();
        std::fs::create_dir_all(dir.join("runs/job")).unwrap();
        std::fs::write(dir.join("runs/job/log.txt"), "ignored").unwrap();

        let report = check_dir(&dir).await;
        assert!(
            report
                .problems
                .contains(&format!("declares {dropped}, which is missing")),
            "{:#?}",
            report.problems
        );
        assert!(
            report.undeclared.contains(&"notes.md".to_owned()),
            "{:#?}",
            report.undeclared
        );
        assert!(
            !report
                .problems
                .iter()
                .any(|problem| problem.contains("notes.md")),
            "{:#?}",
            report.problems
        );
        assert!(
            !report
                .problems
                .iter()
                .any(|problem| problem.contains("runs/"))
                && !report.undeclared.iter().any(|path| path.contains("runs/")),
            "problems={:#?}, undeclared={:#?}",
            report.problems,
            report.undeclared
        );
    }

    #[nuclei::test]
    async fn undeclared_files_do_not_block_check_and_still_validate_readme_and_config() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_minimal(&dir, "review_toolkit");
        let clean = check_dir(&dir).await;
        assert!(serde_json::to_value(&clean)
            .unwrap()
            .get("undeclared")
            .is_none());

        std::fs::create_dir_all(dir.join("exports")).unwrap();
        std::fs::write(dir.join("exports/hirers-2026.csv"), "name,phone\n").unwrap();

        let report = check_dir(&dir).await;
        assert!(report.problems.is_empty(), "{:#?}", report.problems);
        assert_eq!(report.undeclared, vec!["exports/hirers-2026.csv"]);
        assert!(report.digest.is_some());
        assert_eq!(
            serde_json::to_value(&report).unwrap()["undeclared"],
            serde_json::json!(["exports/hirers-2026.csv"])
        );

        let original_readme = std::fs::read_to_string(dir.join("README.md")).unwrap();
        std::fs::write(dir.join("README.md"), "No sections here.\n").unwrap();
        let report = check_dir(&dir).await;
        assert_eq!(report.undeclared, vec!["exports/hirers-2026.csv"]);
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("README.md")),
            "{:#?}",
            report.problems
        );

        std::fs::write(dir.join("README.md"), original_readme).unwrap();
        std::fs::write(dir.join("pack_config.json"), "{ invalid json").unwrap();
        let report = check_dir(&dir).await;
        assert_eq!(report.undeclared, vec!["exports/hirers-2026.csv"]);
        assert!(
            !report.problems.is_empty(),
            "a broken pack_config.json must still fail check"
        );
    }

    #[nuclei::test]
    async fn undeclared_readme_is_a_blocking_problem() {
        let root = tempfile::tempdir().unwrap();
        let built_dir = root.path().join("review_toolkit");
        scaffold_minimal(&built_dir, "review_toolkit");
        let manifest_path = built_dir.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["assets"]
            .as_array_mut()
            .unwrap()
            .retain(|asset| asset.as_str() != Some("README.md"));
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let report = check_dir(&built_dir).await;
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("README.md")),
            "{:#?}",
            report.problems
        );
        assert!(report.digest.is_none());

        let unbuilt_dir = root.path().join("plugin_pack");
        super::super::scaffold::scaffold(
            &unbuilt_dir,
            "plugin_pack",
            &super::super::scaffold::ScaffoldInput {
                namespace: "acme".into(),
                template: Some(super::super::template::Template::PluginTool),
                language: None,
                ux: false,
            },
        )
        .unwrap();
        let manifest_path = unbuilt_dir.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["assets"]
            .as_array_mut()
            .unwrap()
            .retain(|asset| asset.as_str() != Some("README.md"));
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(unbuilt_dir.join("README.md"), "No sections here.\n").unwrap();

        let report = check_dir(&unbuilt_dir).await;
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("pack must declare README.md")),
            "{:#?}",
            report.problems
        );
        assert!(
            !report
                .problems
                .iter()
                .any(|problem| problem.contains("README.md needs sections")),
            "undeclared README.md should not be read as a declared asset: {:#?}",
            report.problems
        );
    }

    #[nuclei::test]
    async fn an_experiment_json_is_reported_unverified() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_minimal(&dir, "review_toolkit");
        std::fs::write(dir.join("experiment.json"), b"{}").unwrap();
        let manifest_path = dir.join("manifest.json");
        let text = std::fs::read_to_string(&manifest_path).unwrap();
        let updated = text.replace("\"assets\": [", "\"assets\": [\n    \"experiment.json\",");
        std::fs::write(&manifest_path, updated).unwrap();
        let report = check_dir(&dir).await;
        assert!(
            report.unverified.contains(&"experiment_scenario"),
            "{:#?}",
            report.unverified
        );
    }

    #[nuclei::test]
    async fn an_undeclared_experiment_json_is_not_reported_unverified() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_minimal(&dir, "review_toolkit");
        std::fs::write(dir.join("experiment.json"), b"{}").unwrap();

        let report = check_dir(&dir).await;
        assert!(report.problems.is_empty(), "{:#?}", report.problems);
        assert_eq!(report.undeclared, vec!["experiment.json"]);
        assert!(
            !report.unverified.contains(&"experiment_scenario"),
            "{:#?}",
            report.unverified
        );
    }

    #[nuclei::test]
    async fn a_directory_that_is_not_a_pack_reports_the_manifest_error() {
        let root = tempfile::tempdir().unwrap();
        let report = check_dir(&root.path().join("empty")).await;
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("manifest.json")),
            "{:#?}",
            report.problems
        );
        assert_eq!(report.pack, None);
    }

    #[nuclei::test]
    async fn pack_check_rejects_node_namespace_plugin_pin() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_page_pack(&dir);
        let path = dir.join("pack_config.json");
        let mut config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        config["tools"] = serde_json::json!([{
            "tools_id": "worker-tools",
            "integrations": {
                "plugins": [{
                    "plugin": "node/order_total"
                }]
            }
        }]);
        std::fs::write(&path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();

        let report = check_dir(&dir).await;
        assert!(
            report.problems.iter().any(|problem| {
                problem.contains("node/order_total")
                    && problem.contains("--source order_total")
                    && problem.contains("acme/order_total")
            }),
            "{:#?}",
            report.problems
        );
    }

    #[nuclei::test]
    async fn pack_check_and_build_reject_schema_asset_omitted_from_manifest_schemas() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("review_toolkit");
        scaffold_minimal(&dir, "review_toolkit");
        std::fs::create_dir_all(dir.join("schemas")).unwrap();
        std::fs::write(
            dir.join("schemas/order.graphql"),
            "type Order { order_id: String }\n",
        )
        .unwrap();
        let manifest_path = dir.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["assets"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!("schemas/order.graphql"));
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let report = check_dir(&dir).await;
        assert!(
            report.problems.iter().any(|problem| {
                problem.contains("schemas/order.graphql") && problem.contains("manifest.schemas")
            }),
            "{:#?}",
            report.problems
        );
        let refused = build(&dir).unwrap_err();
        assert!(
            format!("{refused:#}").contains("manifest.schemas"),
            "{refused:#}"
        );

        manifest["schemas"] = serde_json::json!(["schemas/order.graphql"]);
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let clean = check_dir(&dir).await;
        assert!(clean.problems.is_empty(), "{:#?}", clean.problems);
        assert!(build(&dir).is_ok());

        // Plugin-only packs (no `config`) cannot declare `manifest.schemas`, so
        // `schemas/*.graphql` in `assets` must not trigger a contradictory error.
        let mut plugin_only = read_manifest(&dir).unwrap();
        plugin_only.config = None;
        plugin_only.schemas.clear();
        let mut plugin_only_problems = Vec::new();
        check_declared_schema_assets(&plugin_only, &mut plugin_only_problems);
        assert!(plugin_only_problems.is_empty(), "{plugin_only_problems:#?}");
    }
}
