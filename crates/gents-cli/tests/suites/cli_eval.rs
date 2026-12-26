use crate::support::*;

use anyhow::{Context, Result};

#[test]
fn eval_run_help_and_a_missing_definition_refuses_before_any_run_directory_exists() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let home_dir = tempdir.path().join("home");
    std::fs::create_dir_all(&home_dir)?;

    let help = run_cli_text(&home_dir, &["utils", "eval", "run", "--help"])?;
    assert!(help.contains("--cell"), "{help}");
    for argv in [
        &["utils", "eval", "run", "--help"][..],
        &["utils", "eval", "resume", "--help"],
        &["utils", "optimization", "run", "--help"],
    ] {
        let help = run_cli_text(&home_dir, argv)?;
        assert!(help.contains("Exit status: 0 when the"), "{help}");
        assert!(help.contains("; 2 on a usage error."), "{help}");
    }

    run_init_json(&home_dir, &[])?;
    let fixture = fixture_pack_dir("dependee_fixture");
    let fixture_parent = fixture.parent().context("fixture pack directory")?;
    let cell = "baseline=./dependee_fixture:fixture-dependee";
    let output = std::process::Command::new(cli_bin())
        .env("HOME", &home_dir)
        .env("RUST_LOG", "error")
        .current_dir(fixture_parent)
        .args([
            "utils",
            "eval",
            "run",
            "missing-def",
            "--cell",
            cell,
            "--profile",
            "baseline=local",
            "--run-id",
            "smoke",
        ])
        .output()
        .context("running gents")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "a refusal exits 1: {stderr}");
    assert!(
        stderr.contains("no eval definition \"missing-def\""),
        "{stderr}"
    );
    assert!(
        !home_dir.join(".gents/eval/runs/smoke").exists(),
        "refused before any run directory or trial home is created"
    );
    Ok(())
}

#[test]
fn a_repeated_cell_or_a_stray_or_repeated_profile_exits_2_as_a_usage_error() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let cases: [(&[&str], &str); 3] = [
        (
            &[
                "utils",
                "eval",
                "run",
                "x",
                "--cell",
                "a=p",
                "--profile",
                "other=local",
            ],
            "--profile names cell \"other\", which no --cell declares",
        ),
        (
            &[
                "utils",
                "eval",
                "run",
                "x",
                "--cell",
                "a=p",
                "--profile",
                "a=x",
                "--profile",
                "a=y",
            ],
            "--profile names cell \"a\" more than once",
        ),
        (
            &[
                "utils", "eval", "run", "x", "--cell", "a=p", "--cell", "a=q",
            ],
            "--cell declares cell \"a\" more than once",
        ),
    ];
    for (argv, message) in cases {
        let output = std::process::Command::new(cli_bin())
            .env("HOME", tempdir.path())
            .env("RUST_LOG", "error")
            .args(argv)
            .output()
            .context("running gents")?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(message), "{stderr}");
    }
    Ok(())
}

#[test]
fn eval_cancel_writes_the_marker_before_opening_the_home() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let run_dir = tempdir.path().join(".gents/eval/runs/r1");
    std::fs::create_dir_all(&run_dir)?;
    let output = std::process::Command::new(cli_bin())
        .env("HOME", tempdir.path())
        .env("RUST_LOG", "error")
        .args(["utils", "eval", "cancel", "r1"])
        .output()
        .context("running gents")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}\n{stderr}");
    assert!(run_dir.join("cancel").exists(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("no process is running run r1 now"),
        "{stdout}"
    );
    Ok(())
}

#[test]
fn verify_suites_exits_1_with_its_json_report_when_a_suite_has_problems() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let suite = tempdir.path().join("suites/desk");
    std::fs::create_dir_all(&suite)?;
    std::fs::write(
        suite.join("suite.json"),
        r#"{"id": "../desk", "title": "Desk", "coverage": []}"#,
    )?;
    let verify = |extra: &[&str]| {
        std::process::Command::new(cli_bin())
            .env("HOME", tempdir.path())
            .env("RUST_LOG", "error")
            .args(["utils", "eval", "verify-suites"])
            .arg(tempdir.path().join("suites"))
            .args(extra)
            .output()
            .context("running gents")
    };

    let output = verify(&["--json", "--suite", "../desk"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "problems exit 1: {stderr}");
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("the report is JSON on stdout")?;
    let problems = report["problems"].as_array().context("problems")?;
    assert!(
        problems.iter().any(|problem| problem["area"] == "suite"
            && problem["at"] == "desk/suite.json"
            && problem["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("is not a plain name"))),
        "{report}"
    );

    let output = verify(&["--vectors-dir", "/no/such/vectors"])?;
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("is not a directory"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn eval_export_format_and_output_flags_validate_usage() -> Result<()> {
    let tempdir = tempfile::tempdir().context("creating tempdir")?;
    let help = run_cli_text(tempdir.path(), &["utils", "eval", "export", "--help"])?;
    assert!(help.contains("--format"), "{help}");
    assert!(help.contains("nemo-gym"), "{help}");
    assert!(help.contains("--output-dir"), "{help}");

    let cases: [(&[&str], &str); 4] = [
        (
            &["utils", "eval", "export", "r1", "--format", "nemo-gym"],
            "--format nemo-gym requires --output-dir",
        ),
        (
            &[
                "utils",
                "eval",
                "export",
                "r1",
                "--format",
                "jsonl",
                "--output-dir",
                "out",
            ],
            "--output-dir is only supported with --format nemo-gym",
        ),
        (
            &[
                "utils",
                "eval",
                "export",
                "r1",
                "--format",
                "nemo-gym",
                "--output-dir",
                "out",
                "--output-file",
                "out.jsonl",
            ],
            "--output-file cannot be used with --format nemo-gym",
        ),
        (
            &[
                "utils",
                "eval",
                "export",
                "r1",
                "--format",
                "nemo-gym",
                "--output-dir",
                "out",
                "--calls",
                "final",
            ],
            "--calls final is not supported with --format nemo-gym",
        ),
    ];
    for (argv, message) in cases {
        let output = std::process::Command::new(cli_bin())
            .env("HOME", tempdir.path())
            .env("RUST_LOG", "error")
            .args(argv)
            .output()
            .context("running gents")?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(message), "{stderr}");
    }
    Ok(())
}
