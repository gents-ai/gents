use std::path::Path;
use std::process::Command;

#[test]
fn browser_worker_cancellation_decisions_match_lean() {
    use gents_lean_vocab::families::pack_browser_worker_job_action as family;

    let worker = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../core-packs/web/worker");
    let script = r#"
import json
import sys
from browser_worker import job_action

print(json.dumps(job_action(**json.loads(sys.argv[1]))))
"#;
    family::replay::<String, String>(|input| {
        let output = Command::new("python3")
            .current_dir(&worker)
            .args(["-B", "-c", script])
            .arg(serde_json::to_string(input).unwrap())
            .output()
            .expect("run browser worker with Python");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<String>(&output.stdout).unwrap()
    });
}
