use std::io::Write;

use anyhow::Result;
use gents_eval::package_suites::{package_suites, PackageSuitesOptions};

use crate::cli::EvalPackageSuitesArgs;

pub(super) fn run(args: &EvalPackageSuitesArgs, out: &mut dyn Write) -> Result<()> {
    let pack_name = args
        .pack_name
        .clone()
        .unwrap_or_else(|| PackageSuitesOptions::default_pack_name(&args.suites_dir));
    let report = package_suites(&PackageSuitesOptions {
        suites_dir: args.suites_dir.clone(),
        suites: args.suites.clone(),
        splits: args.splits.clone(),
        pack_name,
        version: args.version.clone(),
        description: args.description.clone(),
        tags: args.tags.clone(),
        out_dir: args.out.clone(),
        archive: args.archive.clone(),
        force: args.force,
    })?;
    if args.json {
        super::write_json(out, &report)?;
    } else {
        write!(out, "{}", report.render())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;
    use gents_eval::package_suites::{PackageSuitesError, PackageSuitesReport};
    use serde_json::{json, Value};

    use super::run;
    use crate::cli::{Cli, Command, EvalCommand, EvalPackageSuitesArgs, UtilsCommand};

    fn write_json(dir: &Path, relative: &str, value: &Value) {
        let path = dir.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    fn synthetic_suites() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_json(
            root,
            "desk/suite.json",
            &json!({ "id": "desk", "title": "Desk", "coverage": ["answers"] }),
        );
        write_json(
            root,
            "desk/manifest.json",
            &json!({
                "manifest_version": 1,
                "name": "desk",
                "version": "0.1.0",
                "description": "Synthetic CLI suite.",
                "authors": ["tests"],
                "assets": [
                    "README.md",
                    "pack_config.json",
                    "cases/val_one.json",
                    "cases/held_one.json"
                ],
                "config": "pack_config.json",
            }),
        );
        std::fs::write(root.join("desk/README.md"), "# Desk\n").unwrap();
        write_json(
            root,
            "desk/pack_config.json",
            &json!({
                "eval_definitions": [{
                    "definition_id": "desk",
                    "comparability_version": 1,
                    "subject": { "kind": "agent", "inference_slots": ["engineer"] },
                    "cases": ["./cases/val_one.json", "./cases/held_one.json"],
                }]
            }),
        );
        for (file, id, split) in [
            ("cases/val_one.json", "val-one", "validation"),
            ("cases/held_one.json", "held-one", "held_out"),
        ] {
            write_json(
                root,
                &format!("desk/{file}"),
                &json!({
                    "case_id": id,
                    "split": split,
                    "stages": [{
                        "stage_id": "ask",
                        "prompt": "Reply ok.",
                        "checks": [{
                            "check": "final_message_matches",
                            "tier": "acceptance",
                            "params": { "all": [{ "matches": "(?i)ok" }] }
                        }]
                    }]
                }),
            );
        }
        dir
    }

    fn parsed(argv: &[&str]) -> EvalPackageSuitesArgs {
        let Some(Command::Utils {
            command:
                UtilsCommand::Eval {
                    command: EvalCommand::PackageSuites(args),
                },
        }) = Cli::try_parse_from(argv).ok().and_then(|cli| cli.command)
        else {
            panic!("{argv:?} is not package-suites");
        };
        args
    }

    #[test]
    fn cli_packages_suites_as_json_and_refuses_held_out() {
        let suites = synthetic_suites();
        let workspace = tempfile::tempdir().unwrap();
        let out_dir = workspace.path().join("pack");
        let archive = workspace.path().join("bench.pack");

        let mut stdout = Vec::new();
        run(
            &parsed(&[
                "gents",
                "utils",
                "eval",
                "package-suites",
                suites.path().to_str().unwrap(),
                "--out",
                out_dir.to_str().unwrap(),
                "--pack-name",
                "cli_bench",
                "--version",
                "1.2.3",
                "--tag",
                "val28",
                "--archive",
                archive.to_str().unwrap(),
                "--json",
            ]),
            &mut stdout,
        )
        .unwrap();

        let report: PackageSuitesReport = serde_json::from_slice(&stdout).unwrap();
        assert_eq!(report.pack_name, "cli_bench");
        assert_eq!(report.version, "1.2.3");
        assert_eq!(report.total_cases, 1);
        assert_eq!(report.tags, vec!["val28"]);
        assert!(report.archive_digest.is_some());
        assert!(archive.is_file());

        let mut err_out = Vec::new();
        let error = run(
            &parsed(&[
                "gents",
                "utils",
                "eval",
                "package-suites",
                suites.path().to_str().unwrap(),
                "--out",
                workspace.path().join("refused").to_str().unwrap(),
                "--split",
                "held_out",
            ]),
            &mut err_out,
        )
        .unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<PackageSuitesError>(),
                Some(PackageSuitesError::HeldOutForbidden)
            ),
            "{error:#}"
        );
        assert!(err_out.is_empty());
    }
}
