use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::cli::{PackNewArgs, PackScaffoldArgs, PackTemplate};

#[derive(Debug, Serialize)]
pub(crate) struct ScaffoldReport {
    pub(crate) pack: String,
    pub(crate) namespace: String,
    pub(crate) template: PackTemplate,
    pub(crate) dir: PathBuf,
    pub(crate) files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) renamed_from: Option<String>,
}

fn shared_template(template: PackTemplate) -> gents_pack::pack::authoring::Template {
    use gents_pack::pack::authoring::Template;
    match template {
        PackTemplate::Minimal => Template::Minimal,
        PackTemplate::Automation => Template::Automation,
        PackTemplate::PluginTool => Template::PluginTool,
        PackTemplate::Assets => Template::Assets,
        PackTemplate::Workflow => Template::Workflow,
    }
}

pub(crate) fn new(args: PackNewArgs) -> Result<()> {
    let dir = PathBuf::from(gents_pack::pack::authoring::pack_name(&args.name));
    if dir.exists() {
        anyhow::ensure!(
            std::fs::read_dir(&dir)?.next().is_none(),
            "{} already exists and is not empty",
            dir.display()
        );
    }
    let report = scaffold(&dir, &args.name, &args.options)?;
    crate::print_json(&serde_json::to_value(report)?)
}

pub(crate) fn init(args: PackScaffoldArgs) -> Result<()> {
    let dir = std::env::current_dir().context("reading the current directory")?;
    let name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .context("the current directory has no usable name")?
        .to_owned();
    let report = scaffold(&dir, &name, &args)?;
    crate::print_json(&serde_json::to_value(report)?)
}

pub(crate) fn scaffold(dir: &Path, name: &str, args: &PackScaffoldArgs) -> Result<ScaffoldReport> {
    let template = args.template.map(shared_template);
    let report = gents_pack::pack::authoring::scaffold(
        dir,
        name,
        &gents_pack::pack::authoring::ScaffoldInput {
            namespace: args.namespace.clone(),
            template,
            language: args.language.clone(),
            ux: args.ux,
        },
    )?;
    let template = match report.template {
        "minimal" => PackTemplate::Minimal,
        "automation" => PackTemplate::Automation,
        "plugin-tool" => PackTemplate::PluginTool,
        "assets" => PackTemplate::Assets,
        "workflow" => PackTemplate::Workflow,
        other => anyhow::bail!("shared scaffold returned unknown template {other:?}"),
    };
    Ok(ScaffoldReport {
        pack: report.pack,
        namespace: report.namespace,
        template,
        dir: report.dir,
        files: report.files,
        renamed_from: report.renamed_from,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(template: PackTemplate) -> PackScaffoldArgs {
        PackScaffoldArgs {
            namespace: "acme".into(),
            template: Some(template),
            language: None,
            ux: false,
        }
    }

    #[nuclei::test]
    async fn every_document_template_passes_the_check_and_builds_unchanged() {
        for template in [
            PackTemplate::Assets,
            PackTemplate::Minimal,
            PackTemplate::Automation,
        ] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("review_toolkit");
            let report = scaffold(&dir, "review_toolkit", &options(template)).unwrap();
            assert!(report.files.contains(&"manifest.json".to_owned()));

            let check = super::super::check::check_dir(&dir).await;
            assert!(
                check.problems.is_empty(),
                "{template:?}: {:#?}",
                check.problems
            );
            let built = super::super::build::build_pack(&dir, None).unwrap();
            assert_eq!(Some(built.digest), check.digest, "{template:?}");
        }
    }

    #[nuclei::test]
    async fn the_plugin_template_builds_and_then_passes_the_check() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("format_check");
        scaffold(&dir, "format_check", &options(PackTemplate::PluginTool)).unwrap();
        let before = super::super::check::check_dir(&dir).await;
        assert!(before.problems.is_empty(), "{:#?}", before.problems);
        {
            let _guard = gents_client_ops::test_support::compile_lock()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            super::super::build::build_pack(&dir, None).unwrap();
        }
        let after = super::super::check::check_dir(&dir).await;
        assert!(after.problems.is_empty(), "{:#?}", after.problems);
        assert!(after.digest.is_some());
    }

    #[test]
    fn an_unchanged_plugin_is_not_recompiled() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("format_check");
        scaffold(
            &dir,
            "format_check",
            &crate::cli::PackScaffoldArgs {
                namespace: "acme".into(),
                template: Some(crate::cli::PackTemplate::PluginTool),
                language: None,
                ux: false,
            },
        )
        .unwrap();
        let _guard = gents_client_ops::test_support::compile_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let artifact = dir.join("plugins/format_check.afb");
        super::super::build::build_pack(&dir, Some(&root.path().join("a.pack"))).unwrap();
        let first = std::fs::metadata(&artifact).unwrap().modified().unwrap();
        super::super::build::build_pack(&dir, Some(&root.path().join("b.pack"))).unwrap();
        assert_eq!(
            std::fs::metadata(&artifact).unwrap().modified().unwrap(),
            first,
            "unchanged source must not be recompiled"
        );

        let stamp = dir.join("target/plugins/format_check/target/gents-build.stamp");
        let recorded = std::fs::read_to_string(&stamp).unwrap();
        let other_builder =
            recorded.replacen(super::super::build::BUILDER_ID, "gents-cli/0.0.0-other", 1);
        assert_ne!(recorded, other_builder, "the stamp records the builder");
        std::fs::write(&stamp, other_builder).unwrap();
        super::super::build::build_pack(&dir, Some(&root.path().join("b2.pack"))).unwrap();
        let rebuilt = std::fs::metadata(&artifact).unwrap().modified().unwrap();
        assert_ne!(rebuilt, first, "another compiler's artifact is rebuilt");
        let first = rebuilt;

        let source = dir.join("plugins/format_check/source/main.rs");
        let edited = std::fs::read_to_string(&source).unwrap() + "\n// edited\n";
        std::fs::write(&source, edited).unwrap();
        super::super::build::build_pack(&dir, Some(&root.path().join("c.pack"))).unwrap();
        assert_ne!(
            std::fs::metadata(&artifact).unwrap().modified().unwrap(),
            first,
            "an edited source is rebuilt"
        );
    }
}
