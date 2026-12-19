use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;

pub const SCHEMA_FILE_SUFFIX: &str = ".schema.json";
const REGENERATE_COMMAND: &str =
    "cargo run --profile fast-dev -p gents-cli --features schema-gen --bin gents-schema-gen";

pub fn assert_committed_schemas_match(dir: &Path, expected: &BTreeMap<String, Value>) {
    let mut actual_files: Vec<String> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read schemas dir {}: {error}", dir.display()))
        .filter_map(|entry| {
            let path = entry.expect("dir entry").path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_str()?;
            name.ends_with(SCHEMA_FILE_SUFFIX).then(|| name.to_owned())
        })
        .collect();
    actual_files.sort();
    let expected_files: Vec<String> = expected.keys().cloned().collect();
    assert_eq!(
        actual_files,
        expected_files,
        "pre-baked schema file set drifted under {}. Regenerate with:\n  {REGENERATE_COMMAND}",
        dir.display()
    );
    for (name, live) in expected {
        let mut rendered = serde_json::to_string_pretty(live).expect("format live schema");
        rendered.push('\n');
        let committed = fs::read_to_string(dir.join(name)).unwrap_or_else(|error| {
            panic!("read committed schema {name} in {}: {error}", dir.display())
        });
        assert_eq!(
            committed,
            rendered,
            "pre-baked schema {name} drifted under {}. Regenerate with:\n  {REGENERATE_COMMAND}",
            dir.display()
        );
    }
}
