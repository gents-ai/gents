use std::io::Write;
use std::path::Path;

use anyhow::Result;
use gents_eval::verify_suites::{verify_suites, VerifySuitesOptions};

use crate::cli::EvalVerifySuitesArgs;

pub(super) async fn run(args: &EvalVerifySuitesArgs, out: &mut dyn Write) -> Result<()> {
    let layering = |suite: &Path| {
        super::subject::layers_on_engineer(suite).map_err(|error| format!("{error:#}"))
    };
    let report = verify_suites(
        &args.suites_dir,
        VerifySuitesOptions {
            suite: args.suite.clone(),
            vectors_dir: args.vectors_dir.clone(),
            check_core_packs: true,
            subject_layering: Some(&layering),
        },
    )
    .await?;
    if args.json {
        super::write_json(out, &report)?;
    } else {
        write!(out, "{}", report.render())?;
    }
    anyhow::ensure!(
        report.passed(),
        "{} problems in the suites under {}",
        report.problems.len(),
        args.suites_dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;
    use gents_pack::pack::core_packs::StarterBundle;
    use serde_json::{json, Value};

    use super::run;
    use crate::cli::{Cli, Command, EvalCommand, EvalVerifySuitesArgs, UtilsCommand};

    fn write(dir: &Path, relative: &str, value: &Value) {
        let path = dir.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    fn suites(prompt: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "matrix.json", &json!({"default": ["desk"]}));
        write(
            root,
            "desk/suite.json",
            &json!({"id": "desk", "title": "Desk", "coverage": ["answers"], "unvectored_cases": 1}),
        );
        write(
            root,
            "desk/manifest.json",
            &json!({
                "manifest_version": 1, "name": "desk", "version": "0.1.0",
                "description": "A synthetic suite.", "authors": ["tests"],
                "assets": ["README.md", "pack_config.json", "cases/dock_code.json"],
                "config": "pack_config.json",
            }),
        );
        std::fs::write(root.join("desk/README.md"), "# Desk\n").unwrap();
        write(
            root,
            "desk/pack_config.json",
            &json!({"eval_definitions": [{
                "definition_id": "desk", "comparability_version": 1,
                "subject": {"kind": "agent", "inference_slots": ["engineer"],
                    "core_packs": StarterBundle::embedded().coordinates()},
                "cases": ["./cases/dock_code.json"],
            }]}),
        );
        write(
            root,
            "desk/cases/dock_code.json",
            &json!({
                "case_id": "dock-code", "split": "train",
                "stages": [{
                    "stage_id": "ask", "prompt": prompt,
                    "checks": [{"check": "final_message_matches", "tier": "acceptance",
                        "params": {"all": [{"matches": "(?i)pier seven"}]}}]
                }]
            }),
        );
        dir
    }

    fn parsed(argv: &[&str]) -> EvalVerifySuitesArgs {
        let Some(Command::Utils {
            command:
                UtilsCommand::Eval {
                    command: EvalCommand::VerifySuites(args),
                },
        }) = Cli::try_parse_from(argv).ok().and_then(|cli| cli.command)
        else {
            panic!("{argv:?} is not verify-suites");
        };
        args
    }

    /// `main` exits non-zero on the error `run` returns, after the report is written.
    #[nuclei::test]
    async fn the_report_is_written_as_json_and_problems_end_in_an_error() {
        let passing = suites("Which pier takes return labels?");
        let dir = passing.path().to_str().unwrap();
        let mut out = Vec::new();
        let passed = run(
            &parsed(&["gents", "utils", "eval", "verify-suites", dir, "--json"]),
            &mut out,
        )
        .await;
        let report: Value = serde_json::from_slice(&out).unwrap();
        assert!(passed.is_ok(), "{report}");
        assert_eq!(report["problems"], json!([]), "{report}");
        assert_eq!(report["suites"][0]["id"], "desk", "{report}");
        assert_eq!(report["suites"][0]["cases"], 1, "{report}");

        let failing = suites(&"Which pier takes return labels? ".repeat(12));
        let dir = failing.path().to_str().unwrap();
        let mut out = Vec::new();
        let error = run(
            &parsed(&[
                "gents",
                "utils",
                "eval",
                "verify-suites",
                dir,
                "--json",
                "--suite",
                "desk",
            ]),
            &mut out,
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("1 problems in the suites under"),
            "{error:#}"
        );
        let report: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(report["problems"][0]["area"], "rule", "{report}");
        assert_eq!(report["problems"][0]["rule"], 2, "{report}");
        assert_eq!(
            report["problems"][0]["at"], "desk/cases/dock_code.json",
            "{report}"
        );

        let missing = passing.path().join("no-such-vectors");
        let mut out = Vec::new();
        let error = run(
            &parsed(&[
                "gents",
                "utils",
                "eval",
                "verify-suites",
                passing.path().to_str().unwrap(),
                "--vectors-dir",
                missing.to_str().unwrap(),
            ]),
            &mut out,
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("is not a directory"),
            "{error:#}"
        );
        assert!(out.is_empty());
    }
}
