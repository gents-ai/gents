use std::path::{Path, PathBuf};

use anyhow::Result;
use gents_pack::pack::archive::{pack_dir, PackArchive};
use gents_store::identity::NodeIdentity;
use serde::Serialize;
use serde_json::json;

use crate::cli::PackCheckArgs;

#[derive(Debug, Serialize)]
pub(crate) struct CheckReport {
    pub(crate) dir: PathBuf,
    pub(crate) pack: Option<String>,
    pub(crate) digest: Option<String>,
    pub(crate) problems: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) undeclared: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) warnings: Vec<String>,
}

pub(crate) async fn check(args: PackCheckArgs) -> Result<()> {
    let dirs = if args.dirs.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        args.dirs
    };
    let mut reports = Vec::with_capacity(dirs.len());
    for dir in &dirs {
        reports.push(check_dir(dir).await);
    }
    let failed = reports
        .iter()
        .filter(|report| !report.problems.is_empty())
        .count();
    crate::print_json(&json!({ "packs": reports }))?;
    anyhow::ensure!(
        failed == 0,
        "{failed} of {} packs failed the check",
        reports.len()
    );
    Ok(())
}

pub(crate) async fn check_dir(dir: &Path) -> CheckReport {
    let shared = gents_pack::pack::authoring::check_dir(dir).await;
    let mut report = CheckReport {
        dir: shared.dir,
        pack: shared.pack,
        digest: shared.digest,
        problems: shared.problems,
        undeclared: shared.undeclared,
        warnings: Vec::new(),
    };
    if !report.problems.is_empty() || report.digest.is_none() {
        return report;
    }

    let manifest = match gents_pack::pack::authoring::read_manifest(dir) {
        Ok(manifest) => manifest,
        Err(error) => {
            report.problems.push(format!("{error:#}"));
            return report;
        }
    };
    let archive = match pack_dir(dir)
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
    if manifest.metadata.kind == gents_pack::pack::PackKind::Documents {
        match gents_pack::pack::authoring::load_config(&archive) {
            Ok(config) => {
                report.warnings =
                    gents_pack::pack::authoring::self_write_warnings(&config.documents);
                if let Err(error) =
                    check_filters(&archive, &config.documents, &mut report.problems).await
                {
                    report.problems.push(format!("{error:#}"));
                }
            }
            Err(error) => report.problems.push(format!("{error:#}")),
        }
    }
    if archive.asset("experiment.json").is_ok() {
        if let Err(error) = validate_archive_scenario(&archive) {
            report.problems.push(format!("{error:#}"));
        }
    }
    report
}

fn validate_archive_scenario(archive: &PackArchive) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let staged = directory.path().join("pack");
    gents_pack::pack::materialize::materialize(archive, &staged)?;
    super::scenario::validate_scenario_defaults(&staged)
}

async fn check_filters(
    archive: &PackArchive,
    config: &gents_documents::PackConfig,
    problems: &mut Vec<String>,
) -> Result<()> {
    if config
        .event_sources
        .iter()
        .all(|source| source.filter.is_none())
    {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let staged = directory.path().join("pack");
    gents_pack::pack::materialize::materialize(archive, &staged)?;
    let identity = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("node.key"),
        None,
    )?;
    let node = std::sync::Arc::new(
        gents::defra_node::Node::builder()
            .with_node_identity_did(identity.did())
            .build()
            .await?,
    );
    gents_store::schema::ensure_runtime_schemas(node.as_ref()).await?;
    let access = gents_store::config_client::ConfigAccess::local(node.clone());
    gents_pack::pack::collection_ownership::apply_pack_schemas_if_present(&access, &staged).await?;
    for source in &config.event_sources {
        let Some(filter) = source.filter.as_deref() else {
            continue;
        };
        let query = format!(
            "{{ {}(filter: {filter}, limit: 1) {{ _docID }} }}",
            source.source_collection
        );
        if let Err(error) = access.execute(&query).await {
            problems.push(format!(
                "event source {} filter is not valid on {}: {}",
                source.event_source_id,
                source.source_collection,
                gents_protocol::error_chain::ErrorChain(&error)
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn event_filters_validate_with_owner_bound_runtime_schemas() {
        let directory = super::super::test_support::fixture_dir("documents_fixture");
        let (bytes, _) = pack_dir(&directory).unwrap();
        let archive = PackArchive::from_bytes(&bytes).unwrap();
        let config = gents_pack::pack::authoring::load_config(&archive).unwrap();
        let mut problems = Vec::new();
        check_filters(&archive, &config.documents, &mut problems)
            .await
            .unwrap();
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[tokio::test]
    async fn every_fixture_pack_passes_the_check() {
        let dirs = super::super::test_support::every_fixture_dir();
        assert!(!dirs.is_empty());
        for dir in dirs {
            let copy = copy_pack(&dir);
            let manifest = gents_pack::pack::authoring::read_manifest(copy.path()).unwrap();
            super::super::test_support::build_unbuilt_plugins(copy.path(), &manifest);
            let report = check_dir(copy.path()).await;
            assert!(
                report.problems.is_empty(),
                "{}: {:#?}",
                dir.display(),
                report.problems
            );
        }
    }

    fn copy_pack(dir: &Path) -> tempfile::TempDir {
        let copy = tempfile::tempdir().unwrap();
        super::super::test_support::copy_tree(dir, copy.path()).unwrap();
        copy
    }

    #[tokio::test]
    async fn missing_and_undeclared_files_are_each_named() {
        let dir = copy_pack(&super::super::test_support::fixture_dir(
            "documents_fixture",
        ));
        let manifest = gents_pack::pack::authoring::read_manifest(dir.path()).unwrap();
        let dropped = manifest.metadata.assets[0].clone();
        std::fs::remove_file(dir.path().join(&dropped)).unwrap();
        std::fs::write(dir.path().join("notes.md"), "stray").unwrap();
        std::fs::create_dir_all(dir.path().join("runs/job")).unwrap();
        std::fs::write(dir.path().join("runs/job/log.txt"), "ignored").unwrap();

        let report = check_dir(dir.path()).await;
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

    #[tokio::test]
    async fn an_invalid_filter_is_reported_with_its_event_source() {
        let dir = copy_pack(&super::super::test_support::fixture_dir(
            "documents_fixture",
        ));
        let config_path = dir.path().join("pack_config.json");
        let text = std::fs::read_to_string(&config_path).unwrap();
        std::fs::write(
            &config_path,
            text.replacen("{ status: {", "{ no_such_field: {", 1),
        )
        .unwrap();
        let report = check_dir(dir.path()).await;
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem
                    .starts_with("event source fixture-worker filter is not valid")),
            "{:#?}",
            report.problems
        );
    }

    #[tokio::test]
    async fn a_scenario_that_fails_validation_fails_the_check() {
        let dir = copy_pack(&super::super::test_support::fixture_dir(
            "documents_fixture",
        ));
        let experiment_path = dir.path().join("experiment.json");
        let text = std::fs::read_to_string(&experiment_path).unwrap();
        std::fs::write(
            &experiment_path,
            text.replacen(
                "\"backend_preset\": \"vllm\"",
                "\"backend_preset\": \"vllm\", \"tool_package\": \"no_such_package\"",
                1,
            ),
        )
        .unwrap();
        let report = check_dir(dir.path()).await;
        assert!(!report.problems.is_empty(), "{:#?}", report.problems);
    }

    #[tokio::test]
    async fn allowed_folders_without_a_tool_root_fail_the_check() {
        let dir = copy_pack(&super::super::test_support::fixture_dir(
            "documents_fixture",
        ));
        let experiment_path = dir.path().join("experiment.json");
        let text = std::fs::read_to_string(&experiment_path).unwrap();
        assert!(
            !text.contains("tool_root"),
            "the fixture declares no tool_root"
        );
        std::fs::write(
            &experiment_path,
            text.replacen('{', r#"{"allowed_folders": [{"path": "/tmp"}],"#, 1),
        )
        .unwrap();
        let report = check_dir(dir.path()).await;
        assert!(
            report
                .problems
                .iter()
                .any(|problem| problem.contains("allowed_folders needs init.tool_root")),
            "{:#?}",
            report.problems
        );
    }

    #[tokio::test]
    async fn an_undeclared_experiment_json_does_not_run_scenario_validation() {
        let dir = copy_pack(&super::super::test_support::fixture_dir(
            "documents_fixture",
        ));
        let manifest_path = dir.path().join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["assets"]
            .as_array_mut()
            .unwrap()
            .retain(|asset| asset.as_str() != Some("experiment.json"));
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.path().join("experiment.json"), "{ invalid json").unwrap();

        let report = check_dir(dir.path()).await;
        assert!(report.problems.is_empty(), "{:#?}", report.problems);
        assert_eq!(report.undeclared, vec!["experiment.json"]);
    }

    #[tokio::test]
    async fn undeclared_schema_files_do_not_affect_filter_checks() {
        let dir = copy_pack(&super::super::test_support::fixture_dir(
            "documents_fixture",
        ));
        std::fs::write(dir.path().join("schemas/stray.graphql"), "not valid {{{").unwrap();
        std::fs::write(dir.path().join("schemas/notes.md"), "stray notes").unwrap();

        let report = check_dir(dir.path()).await;
        assert!(report.problems.is_empty(), "{:#?}", report.problems);
        assert_eq!(
            report.undeclared,
            vec!["schemas/notes.md", "schemas/stray.graphql"]
        );

        let dir = copy_pack(&super::super::test_support::fixture_dir(
            "documents_fixture",
        ));
        let manifest_path = dir.path().join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
        manifest["assets"]
            .as_array_mut()
            .unwrap()
            .retain(|asset| asset.as_str() != Some("experiment.json"));
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("schemas/order.graphql"),
            "type UndeclaredOrder { status: String }\n",
        )
        .unwrap();
        let config_path = dir.path().join("pack_config.json");
        let text = std::fs::read_to_string(&config_path).unwrap();
        std::fs::write(
            &config_path,
            text.replacen("FixtureJob", "UndeclaredOrder", 1),
        )
        .unwrap();

        let report = check_dir(dir.path()).await;
        assert!(
            report.problems.iter().any(|problem| problem
                .starts_with("event source fixture-worker filter is not valid on UndeclaredOrder")),
            "{:#?}",
            report.problems
        );
        assert!(
            report
                .undeclared
                .contains(&"schemas/order.graphql".to_owned()),
            "{:#?}",
            report.undeclared
        );
    }
}
