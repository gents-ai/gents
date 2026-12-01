use std::path::Path;
use std::process::Command;

#[test]
fn browser_worker_cancellation_decisions_match_lean() {
    use gents_lean_vocab::families::pack_browser_worker_job_action as family;

    family::replay::<String, String>(|input| worker_decision("job_action", input));
}

#[test]
fn browser_worker_preparation_decisions_match_lean() {
    use gents_lean_vocab::families::pack_browser_worker_prepared_action as family;

    family::replay::<String, String>(|input| worker_decision("prepared_action", input));
}

fn worker_decision<T>(decision: &str, input: &T) -> String
where
    T: serde::Serialize,
{
    let worker = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core-packs/web/worker");
    let script = r#"
import browser_worker
import json
import sys

print(json.dumps(getattr(browser_worker, sys.argv[1])(**json.loads(sys.argv[2]))))
"#;
    let output = Command::new("python3")
        .current_dir(&worker)
        .args(["-B", "-c", script, decision])
        .arg(serde_json::to_string(input).unwrap())
        .output()
        .expect("run browser worker with Python");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
